param(
    [Parameter(Mandatory = $true)]
    [string]$ExePath,

    [switch]$AllowMissingLoadConfig
)

# Verifies Windows startup compatibility invariants directly on the built PE binary
# (inspired by Argus's scripts/lib/pe-imports.mjs):
# 1. No dynamic VC++ redistributable DLL imports (VCRUNTIME*.dll, MSVCP*.dll, CONCRT*.dll, MSVCR*.dll)
# 2. No OS-version-gated static imports that fail with 0xC0000139 on older Windows 10 / Server 2016
# 3. No comctl32.dll v6-only named imports that break when comctl32 5.82 is bound
# 4. Load Configuration DependentLoadFlags includes 0x800 (LOAD_LIBRARY_SEARCH_SYSTEM32)

$ErrorActionPreference = "Stop"

$resolved = (Resolve-Path $ExePath).Path
[byte[]]$bytes = [System.IO.File]::ReadAllBytes($resolved)

function Read-U16([byte[]]$b, [int]$off) { [System.BitConverter]::ToUInt16($b, $off) }
function Read-U32([byte[]]$b, [int]$off) { [System.BitConverter]::ToUInt32($b, $off) }
function Read-U64([byte[]]$b, [int]$off) { [System.BitConverter]::ToUInt64($b, $off) }

if ($bytes.Length -lt 0x40 -or (Read-U16 $bytes 0) -ne 0x5A4D) {
    throw "Not a valid PE executable: $resolved"
}
$pe = [int](Read-U32 $bytes 0x3C)
if ($pe + 24 -gt $bytes.Length -or (Read-U32 $bytes $pe) -ne 0x4550) {
    throw "Invalid PE header: $resolved"
}

$sectionCount = [int](Read-U16 $bytes ($pe + 6))
$optionalSize = [int](Read-U16 $bytes ($pe + 20))
$optional = $pe + 24
$magic = Read-U16 $bytes $optional
if ($magic -ne 0x10B -and $magic -ne 0x20B) {
    throw ("Unknown PE optional header magic: 0x{0:X}" -f $magic)
}
$isPe32Plus = ($magic -eq 0x20B)
$dirCount = [int](Read-U32 $bytes ($optional + $(if ($isPe32Plus) { 108 } else { 92 })))
$dirTable = $optional + $(if ($isPe32Plus) { 112 } else { 96 })

$sections = @()
for ($i = 0; $i -lt $sectionCount; $i++) {
    $at = $optional + $optionalSize + ($i * 40)
    $vSize = Read-U32 $bytes ($at + 8)
    $va = Read-U32 $bytes ($at + 12)
    $rSize = Read-U32 $bytes ($at + 16)
    $raw = Read-U32 $bytes ($at + 20)
    $sections += [PSCustomObject]@{
        Va = $va
        Size = [Math]::Max($vSize, $rSize)
        Raw = $raw
    }
}

function Rva-ToOffset([uint32]$rva) {
    foreach ($s in $sections) {
        if ($rva -ge $s.Va -and $rva -lt ($s.Va + $s.Size)) {
            $off = [int]($s.Raw + ($rva - $s.Va))
            if ($off -lt $bytes.Length) { return $off }
        }
    }
    throw ("RVA 0x{0:X} falls outside every PE section" -f $rva)
}

function Read-CString([uint32]$rva) {
    $start = Rva-ToOffset $rva
    $end = $start
    while ($end -lt $bytes.Length -and $bytes[$end] -ne 0) { $end++ }
    [System.Text.Encoding]::ASCII.GetString($bytes, $start, $end - $start)
}

function Get-Directory([int]$index) {
    if ($index -ge $dirCount) {
        return [PSCustomObject]@{ Rva = [uint32]0; Size = [uint32]0 }
    }
    [PSCustomObject]@{
        Rva = Read-U32 $bytes ($dirTable + ($index * 8))
        Size = Read-U32 $bytes ($dirTable + ($index * 8) + 4)
    }
}

function Read-Thunks([uint32]$rva) {
    $result = @()
    $step = if ($isPe32Plus) { 8 } else { 4 }
    $at = Rva-ToOffset $rva
    while ($true) {
        $val = if ($isPe32Plus) { Read-U64 $bytes $at } else { [uint64](Read-U32 $bytes $at) }
        if ($val -eq 0) { break }
        $byOrdinal = if ($isPe32Plus) { ($val -shr 63) -ne 0 } else { ($val -shr 31) -ne 0 }
        if ($byOrdinal) {
            $result += ("#{0}" -f ($val -band 0xFFFF))
        } else {
            $hintRva = [uint32]($val -band 0x7FFFFFFF)
            $result += Read-CString ($hintRva + 2)
        }
        $at += $step
    }
    $result
}

$imports = @{}

$impDir = Get-Directory 1
if ($impDir.Rva -ne 0) {
    $at = Rva-ToOffset $impDir.Rva
    while ($true) {
        $lookup = Read-U32 $bytes $at
        $nameRva = Read-U32 $bytes ($at + 12)
        $iat = Read-U32 $bytes ($at + 16)
        if ($lookup -eq 0 -and $nameRva -eq 0 -and $iat -eq 0) { break }
        $dll = (Read-CString $nameRva).ToLowerInvariant()
        $syms = Read-Thunks $(if ($lookup -ne 0) { $lookup } else { $iat })
        if (-not $imports.ContainsKey($dll)) { $imports[$dll] = @() }
        $imports[$dll] += $syms
        $at += 20
    }
}

$delayDir = Get-Directory 13
if ($delayDir.Rva -ne 0) {
    $at = Rva-ToOffset $delayDir.Rva
    while ($true) {
        $nameRva = Read-U32 $bytes ($at + 4)
        $lookup = Read-U32 $bytes ($at + 16)
        if ($nameRva -eq 0) { break }
        $dll = (Read-CString $nameRva).ToLowerInvariant()
        $syms = if ($lookup -ne 0) { Read-Thunks $lookup } else { @() }
        if (-not $imports.ContainsKey($dll)) { $imports[$dll] = @() }
        $imports[$dll] += $syms
        $at += 32
    }
}

$errors = @()

# 1. Disallow dynamic VC++ runtime DLLs (must be statically linked via build.rs).
foreach ($dll in $imports.Keys) {
    if ($dll -match '^(vcruntime|msvcp|concrt|msvcr)[0-9_]*\.dll$') {
        $errors += "Unexpected VC++ redistributable import: $dll ($($imports[$dll] -join ', '))"
    }
}

# 2. Disallow version-gated kernel32 static imports that break Win10 < 1709 / Server 2016 / Win8.1.
$bannedKernel32 = @(
    "IsWow64Process2",
    "GetProcessInformation",
    "SetProcessInformation"
)
if ($imports.ContainsKey("kernel32.dll")) {
    foreach ($sym in $bannedKernel32) {
        if ($imports["kernel32.dll"] -contains $sym) {
            $errors += "Banned version-gated static import from kernel32.dll: $sym"
        }
    }
}

# 3. Disallow comctl32 v6-only named imports (fail if comctl32 5.82 is loaded without activation context).
$bannedComctl32 = @(
    "TaskDialog",
    "TaskDialogIndirect",
    "GetWindowSubclass",
    "SetWindowSubclass",
    "RemoveWindowSubclass",
    "DefSubclassProc",
    "LoadIconWithScaleDown"
)
if ($imports.ContainsKey("comctl32.dll")) {
    foreach ($sym in $bannedComctl32) {
        if ($imports["comctl32.dll"] -contains $sym) {
            $errors += "Banned comctl32.dll v6-only named import: $sym"
        }
    }
}

# 4. Verify Load Config DependentLoadFlags includes 0x800 (LOAD_LIBRARY_SEARCH_SYSTEM32).
# IMAGE_LOAD_CONFIG_DIRECTORY64: DependentLoadFlags (WORD) is at offset 0xC0 (192).
# IMAGE_LOAD_CONFIG_DIRECTORY32: DependentLoadFlags (WORD) is at offset 0x84 (132).
$loadCfgDir = Get-Directory 10
$depFlags = $null
if ($loadCfgDir.Rva -ne 0) {
    $cfgAt = Rva-ToOffset $loadCfgDir.Rva
    $cfgSize = Read-U32 $bytes $cfgAt
    $depOff = if ($isPe32Plus) { 0xC0 } else { 0x84 }
    if ($cfgSize -ge ($depOff + 2)) {
        $depFlags = Read-U16 $bytes ($cfgAt + $depOff)
    }
}
if ($null -eq $depFlags) {
    if (-not $AllowMissingLoadConfig) {
        $errors += "PE Load Config DependentLoadFlags does not include 0x0800 (LOAD_LIBRARY_SEARCH_SYSTEM32): missing"
    }
} elseif (($depFlags -band 0x0800) -eq 0) {
    $errors += ("PE Load Config DependentLoadFlags does not include 0x0800 (LOAD_LIBRARY_SEARCH_SYSTEM32): 0x{0:X4}" -f $depFlags)
}

if ($errors.Count -gt 0) {
    Write-Error ("Windows compatibility check failed for ${resolved}:`n - " + ($errors -join "`n - "))
    exit 1
}

$flagsText = if ($null -eq $depFlags) { "none (skipped)" } else { "0x{0:X4}" -f $depFlags }
Write-Host ("PE compatibility check passed: {0} ({1} imported DLLs, DependentLoadFlags={2})" -f $resolved, $imports.Count, $flagsText)
