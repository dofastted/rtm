; Inno Setup script for Rust Task Manager (x64 & ARM64).
;
; Build example:
;   iscc /DMyVersion=0.3.0 /DMyArch=x64 /DMyExePath=target\release\rtm.exe /DMyOutDir=dist packaging\windows\rtm.iss
;   iscc /DMyVersion=0.3.0 /DMyArch=arm64 /DMyExePath=dist-arm64\rtm.exe /DMyOutDir=dist packaging\windows\rtm.iss

#ifndef MyVersion
  #define MyVersion "0.3.0"
#endif

#ifndef MyArch
  #define MyArch "x64"
#endif

#ifndef MyExePath
  #define MyExePath "..\..\target\release\rtm.exe"
#endif

#ifndef MyOutDir
  #define MyOutDir "..\..\dist"
#endif

#if MyArch == "arm64"
  #define ArchAllowed "arm64"
  #define Arch64BitMode "arm64"
#else
  #define ArchAllowed "x64compatible"
  #define Arch64BitMode "x64compatible"
#endif

[Setup]
; Keep AppId stable across upgrades; install.rs recognizes RustTaskManager_is1.
AppId=RustTaskManager
AppName=Rust Task Manager
AppVersion={#MyVersion}
AppVerName=Rust Task Manager {#MyVersion}
AppPublisher=Rust Task Manager contributors
AppPublisherURL=https://github.com/dofastted/rtm
AppSupportURL=https://github.com/dofastted/rtm/issues
AppUpdatesURL=https://github.com/dofastted/rtm/releases
; Matches src/install.rs install_dir(): C:\Program Files\Rust Task Manager
DefaultDirName={autopf}\Rust Task Manager
DefaultGroupName=Rust Task Manager
DisableProgramGroupPage=yes
LicenseFile=..\..\LICENSE
SetupIconFile=..\..\assets\icon.ico
UninstallDisplayIcon={app}\rtm.exe
UninstallDisplayName=Rust Task Manager
OutputDir={#MyOutDir}
OutputBaseFilename=rtm-{#MyVersion}-windows-{#MyArch}-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
PrivilegesRequired=admin
ArchitecturesAllowed={#ArchAllowed}
ArchitecturesInstallIn64BitMode={#Arch64BitMode}
CloseApplications=force
CloseApplicationsFilter=rtm.exe
RestartApplications=no
ShowLanguageDialog=auto

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
#if FileExists(SourcePath + "Languages\ChineseSimplified.isl")
Name: "chinesesimplified"; MessagesFile: "Languages\ChineseSimplified.isl"
#elif FileExists(CompilerPath + "Languages\ChineseSimplified.isl")
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
#endif
#if FileExists(CompilerPath + "Languages\Japanese.isl")
Name: "japanese"; MessagesFile: "compiler:Languages\Japanese.isl"
#endif

[CustomMessages]
english.TaskReplaceTaskMgr=Use as default Task Manager (replace Ctrl+Shift+Esc)
english.TaskAutostart=Start automatically with Windows (in taskbar tray)
english.LaunchApp=Launch Rust Task Manager
#if FileExists(SourcePath + "Languages\ChineseSimplified.isl") || FileExists(CompilerPath + "Languages\ChineseSimplified.isl")
chinesesimplified.TaskReplaceTaskMgr=设为默认任务管理器（接管 Ctrl+Shift+Esc）
chinesesimplified.TaskAutostart=随 Windows 自动启动（后台托盘运行）
chinesesimplified.LaunchApp=启动 Rust Task Manager
#endif
#if FileExists(CompilerPath + "Languages\Japanese.isl")
japanese.TaskReplaceTaskMgr=既定のタスク マネージャーとして使用する（Ctrl+Shift+Esc）
japanese.TaskAutostart=Windows 起動時に自動開始する（トレイ常駐）
japanese.LaunchApp=Rust Task Manager を起動する
#endif

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "replacetaskmgr"; Description: "{cm:TaskReplaceTaskMgr}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "autostart"; Description: "{cm:TaskAutostart}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#MyExePath}"; DestDir: "{app}"; DestName: "rtm.exe"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{commonprograms}\Rust Task Manager"; Filename: "{app}\rtm.exe"
Name: "{commondesktop}\Rust Task Manager"; Filename: "{app}\rtm.exe"; Tasks: desktopicon

[Registry]
; Matches src/sys/shell.rs RUN_KEY / RUN_VALUE
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "RustTaskManager"; ValueData: """{app}\rtm.exe"" --tray"; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\rtm.exe"; Parameters: "--taskmgr=use"; Flags: runhidden waituntilterminated; Tasks: replacetaskmgr
Filename: "{app}\rtm.exe"; Parameters: "--after-setup"; Description: "{cm:LaunchApp}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Always hand Ctrl+Shift+Esc back to Windows Task Manager before removing files.
Filename: "{app}\rtm.exe"; Parameters: "--taskmgr=restore"; RunOnceId: "RestoreWindowsTaskManager"; Flags: runhidden waituntilterminated
