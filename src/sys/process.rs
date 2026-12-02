//! Process enumeration (one `NtQuerySystemInformation` call per sample) and process actions.

use super::fileinfo::FileMetaCache;
use super::nt::{self, SystemProcessInformation, SystemThreadInformation};
use super::util::{Handle, err_msg, filetime_to_unix, from_wide_buf, pcwstr, wide};
use crate::model::{Affinity, Arch, Priority, Proc, ProcStatus};
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    ERROR_NOT_ALL_ASSIGNED, GENERIC_WRITE, GetLastError, HANDLE, LUID,
};
use windows::Win32::Security::{
    AdjustTokenPrivileges, GetLengthSid, GetTokenInformation, LUID_AND_ATTRIBUTES,
    LookupAccountSidW, LookupPrivilegeValueW, PSID, SE_PRIVILEGE_ENABLED, SID_NAME_USE,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_ELEVATION, TOKEN_PRIVILEGES, TOKEN_QUERY, TOKEN_USER,
    TokenElevation, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_MODE,
};
use windows::Win32::System::Diagnostics::Debug::{
    MiniDumpWithFullMemory, MiniDumpWithFullMemoryInfo, MiniDumpWithHandleData,
    MiniDumpWithThreadInfo, MiniDumpWithUnloadedModules, MiniDumpWriteDump,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::SystemInformation::{
    GetNativeSystemInfo, IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64,
    IMAGE_FILE_MACHINE_ARMNT, IMAGE_FILE_MACHINE_I386, IMAGE_FILE_MACHINE_UNKNOWN,
    PROCESSOR_ARCHITECTURE_AMD64, PROCESSOR_ARCHITECTURE_ARM, PROCESSOR_ARCHITECTURE_ARM64,
    PROCESSOR_ARCHITECTURE_INTEL, SYSTEM_INFO,
};
use windows::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetPriorityClass,
    GetProcessAffinityMask, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, IsWow64Process,
    NORMAL_PRIORITY_CLASS, OpenProcess, OpenProcessToken, PROCESS_ACCESS_RIGHTS,
    PROCESS_DUP_HANDLE, PROCESS_INFORMATION_CLASS, PROCESS_NAME_WIN32,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SET_INFORMATION, PROCESS_SUSPEND_RESUME, PROCESS_TERMINATE, PROCESS_VM_READ,
    ProcessPowerThrottling, QueryFullProcessImageNameW, REALTIME_PRIORITY_CLASS, SetPriorityClass,
    SetProcessAffinityMask, TerminateProcess,
};
use windows::core::{BOOL, PCWSTR, PWSTR, s, w};

type IsWow64Process2Fn =
    unsafe extern "system" fn(HANDLE, *mut IMAGE_FILE_MACHINE, *mut IMAGE_FILE_MACHINE) -> BOOL;
type GetProcessInformationFn =
    unsafe extern "system" fn(HANDLE, PROCESS_INFORMATION_CLASS, *mut c_void, u32) -> BOOL;
type SetProcessInformationFn =
    unsafe extern "system" fn(HANDLE, PROCESS_INFORMATION_CLASS, *const c_void, u32) -> BOOL;

/// Dynamically resolves optional `kernel32.dll` APIs that do not exist on older Windows versions
/// (for example `IsWow64Process2` was added in Windows 10 1709 / Server 2019, and static imports
/// would fail OS loading with `0xC0000139` on Windows 10 1507-1703 / LTSC 2016 / Server 2016).
struct Kernel32Compat {
    is_wow64_process2: Option<IsWow64Process2Fn>,
    get_process_information: Option<GetProcessInformationFn>,
    set_process_information: Option<SetProcessInformationFn>,
    native_arch: Arch,
}

fn kernel32_compat() -> &'static Kernel32Compat {
    static COMPAT: OnceLock<Kernel32Compat> = OnceLock::new();
    COMPAT.get_or_init(|| unsafe {
        let module = GetModuleHandleW(w!("kernel32.dll")).ok();
        let is_wow64_process2 = module
            .and_then(|m| GetProcAddress(m, s!("IsWow64Process2")))
            .map(|f| {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, IsWow64Process2Fn>(f)
            });
        let get_process_information =
            module
                .and_then(|m| GetProcAddress(m, s!("GetProcessInformation")))
                .map(|f| {
                    std::mem::transmute::<
                        unsafe extern "system" fn() -> isize,
                        GetProcessInformationFn,
                    >(f)
                });
        let set_process_information =
            module
                .and_then(|m| GetProcAddress(m, s!("SetProcessInformation")))
                .map(|f| {
                    std::mem::transmute::<
                        unsafe extern "system" fn() -> isize,
                        SetProcessInformationFn,
                    >(f)
                });
        let mut sys_info = SYSTEM_INFO::default();
        GetNativeSystemInfo(&mut sys_info);
        let native_arch = match sys_info.Anonymous.Anonymous.wProcessorArchitecture {
            PROCESSOR_ARCHITECTURE_AMD64 => Arch::X64,
            PROCESSOR_ARCHITECTURE_ARM64 => Arch::Arm64,
            PROCESSOR_ARCHITECTURE_INTEL => Arch::X86,
            PROCESSOR_ARCHITECTURE_ARM => Arch::Arm,
            _ => Arch::Unknown,
        };
        Kernel32Compat {
            is_wow64_process2,
            get_process_information,
            set_process_information,
            native_arch,
        }
    })
}

fn arch_from_machine(machine: IMAGE_FILE_MACHINE) -> Arch {
    if machine == IMAGE_FILE_MACHINE_AMD64 {
        Arch::X64
    } else if machine == IMAGE_FILE_MACHINE_I386 {
        Arch::X86
    } else if machine == IMAGE_FILE_MACHINE_ARM64 {
        Arch::Arm64
    } else if machine == IMAGE_FILE_MACHINE_ARMNT {
        Arch::Arm
    } else {
        Arch::Unknown
    }
}

/// Detect process architecture via `IsWow64Process2` when available (Win10 1709+), falling back
/// to `IsWow64Process` + `GetNativeSystemInfo` on older Windows builds.
fn query_process_arch(handle: HANDLE) -> Arch {
    let compat = kernel32_compat();
    if let Some(is_wow64_process2) = compat.is_wow64_process2 {
        let mut pm = IMAGE_FILE_MACHINE::default();
        let mut nm = IMAGE_FILE_MACHINE::default();
        if unsafe { is_wow64_process2(handle, &mut pm, &mut nm) }.as_bool() {
            let m = if pm == IMAGE_FILE_MACHINE_UNKNOWN {
                nm
            } else {
                pm
            };
            return arch_from_machine(m);
        }
    }
    let mut wow64 = BOOL::default();
    if unsafe { IsWow64Process(handle, &mut wow64) }.is_ok() {
        return if wow64.as_bool() {
            Arch::X86
        } else {
            compat.native_arch
        };
    }
    Arch::Unknown
}

/// Details that do not change during the lifetime of a process. Looking them up needs several
/// system calls (and disk access for the version resource), so it happens once per process,
/// lazily and time-boxed - never all at once.
struct StaticInfo {
    name: Arc<str>,
    exe: Arc<str>,
    /// File description, falling back to the image name.
    description: Arc<str>,
    company: Arc<str>,
    cmdline: Arc<str>,
    user: Arc<str>,
    arch: Arch,
    elevated: Option<bool>,
    resolved: bool,
}

struct Prev {
    create_time: i64,
    cpu_100ns: i64,
    read: i64,
    write: i64,
    base_priority: i32,
    priority: Priority,
}

pub struct ProcessSampler {
    buf: Vec<u64>,
    prev: HashMap<u32, Prev>,
    prev_time: Option<Instant>,
    statics: HashMap<u32, (i64, Arc<StaticInfo>)>,
    /// Processes whose details still have to be looked up: (pid, creation time).
    pending: VecDeque<(u32, i64)>,
    meta: FileMetaCache,
    sid_names: HashMap<Vec<u8>, Arc<str>>,
    ncpu: f64,
    empty: Arc<str>,
    system_user: Arc<str>,
}

impl ProcessSampler {
    pub fn new(logical_cpus: u32) -> Self {
        Self {
            buf: vec![0u64; 64 * 1024],
            prev: HashMap::new(),
            prev_time: None,
            statics: HashMap::new(),
            pending: VecDeque::new(),
            meta: FileMetaCache::default(),
            sid_names: HashMap::new(),
            ncpu: logical_cpus.max(1) as f64,
            empty: Arc::from(""),
            system_user: Arc::from("SYSTEM"),
        }
    }

    /// Number of processes whose details have not been looked up yet.
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Take one sample of all processes: a single system call plus cheap arithmetic.
    /// Details of new processes are *not* looked up here, see [`Self::resolve_pending`].
    pub fn sample(&mut self) -> Vec<Proc> {
        let now = Instant::now();
        let elapsed = self
            .prev_time
            .map(|t| now.duration_since(t).as_secs_f64())
            .unwrap_or(0.0);
        self.prev_time = Some(now);

        // Grow the buffer until the snapshot fits; it is reused for every sample.
        let mut used = 0usize;
        for _ in 0..8 {
            let mut ret = 0u32;
            let len = (self.buf.len() * 8) as u32;
            let status = unsafe {
                nt::NtQuerySystemInformation(
                    nt::SYSTEM_PROCESS_INFORMATION,
                    self.buf.as_mut_ptr() as *mut c_void,
                    len,
                    &mut ret,
                )
            };
            if status == nt::STATUS_INFO_LENGTH_MISMATCH || status == nt::STATUS_BUFFER_TOO_SMALL {
                let want = (ret as usize).max(len as usize * 2) + 64 * 1024;
                self.buf = vec![0u64; want.div_ceil(8)];
                continue;
            }
            if status < 0 {
                return Vec::new();
            }
            used = if ret == 0 {
                len as usize
            } else {
                (ret as usize).min(len as usize)
            };
            break;
        }
        if used == 0 {
            return Vec::new();
        }

        let base = self.buf.as_ptr() as *const u8;
        let mut out: Vec<Proc> = Vec::with_capacity(self.prev.len() + 16);
        let mut new_prev: HashMap<u32, Prev> = HashMap::with_capacity(self.prev.len() + 16);
        let mut offset = 0usize;

        loop {
            if offset + size_of::<SystemProcessInformation>() > used {
                break;
            }
            // SAFETY: bounds checked above. Copied out with an unaligned read: Windows aligns the
            // entries to 8 bytes, but other implementations of the API (Wine) do not.
            let spi: SystemProcessInformation =
                unsafe { std::ptr::read_unaligned(base.add(offset) as *const _) };
            let pid = spi.unique_process_id as u32;

            // Suspended = every thread is waiting with reason "Suspended".
            let mut status = ProcStatus::Running;
            let nthreads = spi.number_of_threads as usize;
            if nthreads > 0 && pid > 4 {
                let threads_off = offset + size_of::<SystemProcessInformation>();
                if threads_off + nthreads * size_of::<SystemThreadInformation>() <= used {
                    let all_suspended = (0..nthreads).all(|i| {
                        let t: SystemThreadInformation = unsafe {
                            std::ptr::read_unaligned(
                                base.add(threads_off + i * size_of::<SystemThreadInformation>())
                                    as *const _,
                            )
                        };
                        t.thread_state == 5 && t.wait_reason == 5
                    });
                    if all_suspended {
                        status = ProcStatus::Suspended;
                    }
                }
            }

            let cpu_100ns = spi.kernel_time.wrapping_add(spi.user_time);
            let (mut cpu, mut d_cpu, mut d_read, mut d_write) = (0f32, 0u64, 0u64, 0u64);
            let base_priority = spi.base_priority;
            let mut priority = None;
            if let Some(p) = self.prev.get(&pid) {
                if p.create_time == spi.create_time && p.base_priority == base_priority {
                    priority = Some(p.priority);
                }
                if p.create_time == spi.create_time && elapsed > 0.0 {
                    let d = (cpu_100ns - p.cpu_100ns).max(0);
                    cpu =
                        ((d as f64 / (elapsed * 1e7 * self.ncpu)) * 100.0).clamp(0.0, 100.0) as f32;
                    d_cpu = d as u64 / 10_000;
                    d_read = (spi.read_transfer_count - p.read).max(0) as u64;
                    d_write = (spi.write_transfer_count - p.write).max(0) as u64;
                }
            }
            // The priority class is asked for once, and again only when the base priority changes.
            let priority = priority.unwrap_or_else(|| {
                if pid == 0 {
                    Priority::Unknown
                } else {
                    query_priority(pid).unwrap_or(Priority::from_base(base_priority))
                }
            });
            new_prev.insert(
                pid,
                Prev {
                    create_time: spi.create_time,
                    cpu_100ns,
                    read: spi.read_transfer_count,
                    write: spi.write_transfer_count,
                    base_priority,
                    priority,
                },
            );

            // Known process: reuse everything that cannot change (no allocation, no system call).
            let st = match self.statics.get(&pid) {
                Some((ct, info)) if *ct == spi.create_time => info.clone(),
                _ => {
                    let info =
                        Arc::new(self.basic_info(pid, unsafe { spi.image_name.to_string_lossy() }));
                    if !info.resolved {
                        self.pending.push_back((pid, spi.create_time));
                    }
                    self.statics.insert(pid, (spi.create_time, info.clone()));
                    info
                }
            };

            let efficiency = pid > 4 && priority == Priority::Idle && query_efficiency(pid);
            let private_ws = if spi.working_set_private_size > 0 {
                spi.working_set_private_size as u64
            } else {
                spi.working_set_size as u64
            };

            out.push(Proc {
                pid,
                ppid: spi.inherited_from_unique_process_id as u32,
                name: st.name.clone(),
                exe: st.exe.clone(),
                description: st.description.clone(),
                company: st.company.clone(),
                cmdline: st.cmdline.clone(),
                user: st.user.clone(),
                resolved: st.resolved,
                session: spi.session_id,
                status,
                efficiency,
                priority,
                arch: st.arch,
                elevated: st.elevated,
                start_unix: filetime_to_unix(spi.create_time),
                create_time: spi.create_time,
                cpu,
                cpu_time_ms: (cpu_100ns.max(0) as u64) / 10_000,
                mem: if pid == 0 { 0 } else { private_ws },
                working_set: spi.working_set_size as u64,
                peak_working_set: spi.peak_working_set_size as u64,
                commit: spi.pagefile_usage as u64,
                threads: spi.number_of_threads,
                handles: spi.handle_count,
                page_faults: spi.page_fault_count,
                io_read_bps: if elapsed > 0.0 {
                    d_read as f64 / elapsed
                } else {
                    0.0
                },
                io_write_bps: if elapsed > 0.0 {
                    d_write as f64 / elapsed
                } else {
                    0.0
                },
                io_read_total: spi.read_transfer_count.max(0) as u64,
                io_write_total: spi.write_transfer_count.max(0) as u64,
                delta_cpu_ms: if pid == 0 { 0 } else { d_cpu },
                delta_read: d_read,
                delta_write: d_write,
                gpu_engine: self.empty.clone(),
                ..Default::default()
            });

            if spi.next_entry_offset == 0 {
                break;
            }
            offset += spi.next_entry_offset as usize;
        }

        self.prev = new_prev;
        // Forget static info of processes that have exited.
        if self.statics.len() > out.len() + 64 {
            let prev = &self.prev;
            self.statics.retain(|pid, (ct, _)| {
                prev.get(pid).map(|p| p.create_time == *ct).unwrap_or(false)
            });
        }
        out
    }

    /// What is known without opening the process: just its name.
    fn basic_info(&self, pid: u32, image_name: String) -> StaticInfo {
        let name: Arc<str> = if pid == 0 {
            Arc::from("System Idle Process")
        } else if image_name.is_empty() {
            if pid == 4 {
                Arc::from("System")
            } else {
                Arc::from(format!("pid {pid}").as_str())
            }
        } else {
            Arc::from(image_name.as_str())
        };
        let mut info = StaticInfo {
            description: name.clone(),
            name,
            exe: self.empty.clone(),
            company: self.empty.clone(),
            cmdline: self.empty.clone(),
            user: self.empty.clone(),
            arch: Arch::Unknown,
            elevated: None,
            resolved: false,
        };
        if pid == 0 {
            info.description = Arc::from("Percentage of time the processor is idle");
            info.user = self.system_user.clone();
            info.resolved = true;
        } else if pid == 4 {
            info.description = Arc::from("NT Kernel & System");
            info.user = self.system_user.clone();
            info.resolved = true;
        }
        info
    }

    /// Look up details of new processes for at most `budget`. Returns how many are still waiting.
    pub fn resolve_pending(&mut self, budget: Duration) -> usize {
        let start = Instant::now();
        while let Some((pid, ct)) = self.pending.pop_front() {
            let name = match self.statics.get(&pid) {
                Some((cur, info)) if *cur == ct => info.name.clone(),
                _ => continue, // exited (or pid reused) in the meantime
            };
            let info = Arc::new(self.query_static(pid, name));
            self.statics.insert(pid, (ct, info));
            if start.elapsed() >= budget {
                break;
            }
        }
        self.pending.len()
    }

    /// Copy freshly resolved details into an existing sample. Returns true if anything changed.
    pub fn apply_resolved(&self, procs: &mut [Proc]) -> bool {
        let mut changed = false;
        for p in procs.iter_mut().filter(|p| !p.resolved) {
            if let Some((ct, st)) = self.statics.get(&p.pid)
                && *ct == p.create_time
                && st.resolved
            {
                p.exe = st.exe.clone();
                p.description = st.description.clone();
                p.company = st.company.clone();
                p.cmdline = st.cmdline.clone();
                p.user = st.user.clone();
                p.arch = st.arch;
                p.elevated = st.elevated;
                p.resolved = true;
                changed = true;
            }
        }
        changed
    }

    fn query_static(&mut self, pid: u32, name: Arc<str>) -> StaticInfo {
        let mut info = StaticInfo {
            description: name.clone(),
            name,
            exe: self.empty.clone(),
            company: self.empty.clone(),
            cmdline: self.empty.clone(),
            user: self.empty.clone(),
            arch: Arch::Unknown,
            elevated: None,
            resolved: true,
        };

        let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
            // Protected / kernel pseudo processes (Registry, Memory Compression, ...).
            if matches!(
                &*info.name,
                "Registry" | "Memory Compression" | "Secure System" | "vmmem" | "MemCompression"
            ) {
                info.user = self.system_user.clone();
            }
            return info;
        };
        let h = Handle(h);

        unsafe {
            // Image path
            let mut buf = vec![0u16; 1024];
            let mut size = buf.len() as u32;
            if QueryFullProcessImageNameW(
                h.raw(),
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut size,
            )
            .is_ok()
            {
                let exe = String::from_utf16_lossy(&buf[..size as usize]);
                let meta = self.meta.get(&exe);
                if !meta.description.is_empty() {
                    info.description = meta.description;
                }
                info.company = meta.company;
                info.exe = Arc::from(exe.as_str());
            }

            // Architecture (uses IsWow64Process2 when available, falling back to IsWow64Process)
            info.arch = query_process_arch(h.raw());

            // Command line (Windows 8.1+)
            info.cmdline = Arc::from(query_cmdline(h.raw()).as_str());

            // Owner and elevation
            let mut token = HANDLE::default();
            if OpenProcessToken(h.raw(), TOKEN_QUERY, &mut token).is_ok() {
                let token = Handle(token);
                let mut tbuf = vec![0u64; 48];
                let mut ret = 0u32;
                if GetTokenInformation(
                    token.raw(),
                    TokenUser,
                    Some(tbuf.as_mut_ptr() as *mut c_void),
                    (tbuf.len() * 8) as u32,
                    &mut ret,
                )
                .is_ok()
                {
                    let tu = &*(tbuf.as_ptr() as *const TOKEN_USER);
                    info.user = self.sid_name(tu.User.Sid);
                }
                let mut elev = TOKEN_ELEVATION::default();
                if GetTokenInformation(
                    token.raw(),
                    TokenElevation,
                    Some(&mut elev as *mut _ as *mut c_void),
                    size_of::<TOKEN_ELEVATION>() as u32,
                    &mut ret,
                )
                .is_ok()
                {
                    info.elevated = Some(elev.TokenIsElevated != 0);
                }
            }
        }
        info
    }

    /// Resolve a SID to an account name, cached.
    unsafe fn sid_name(&mut self, sid: PSID) -> Arc<str> {
        unsafe {
            if sid.0.is_null() {
                return self.empty.clone();
            }
            let len = GetLengthSid(sid) as usize;
            if len == 0 || len > 256 {
                return self.empty.clone();
            }
            let key = std::slice::from_raw_parts(sid.0 as *const u8, len).to_vec();
            if let Some(n) = self.sid_names.get(&key) {
                return n.clone();
            }
            let mut name = [0u16; 256];
            let mut name_len = name.len() as u32;
            let mut domain = [0u16; 256];
            let mut domain_len = domain.len() as u32;
            let mut sid_use = SID_NAME_USE::default();
            let resolved: Arc<str> = if LookupAccountSidW(
                PCWSTR::null(),
                sid,
                Some(PWSTR(name.as_mut_ptr())),
                &mut name_len,
                Some(PWSTR(domain.as_mut_ptr())),
                &mut domain_len,
                &mut sid_use,
            )
            .is_ok()
            {
                Arc::from(from_wide_buf(&name).as_str())
            } else {
                self.empty.clone()
            };
            self.sid_names.insert(key, resolved.clone());
            resolved
        }
    }
}

unsafe fn query_cmdline(h: HANDLE) -> String {
    unsafe {
        let mut buf = vec![0u64; 1024];
        for _ in 0..2 {
            let mut ret = 0u32;
            let len = (buf.len() * 8) as u32;
            let status = nt::NtQueryInformationProcess(
                h,
                nt::PROCESS_COMMAND_LINE_INFORMATION,
                buf.as_mut_ptr() as *mut c_void,
                len,
                &mut ret,
            );
            if (status == nt::STATUS_INFO_LENGTH_MISMATCH
                || status == nt::STATUS_BUFFER_TOO_SMALL
                || status == nt::STATUS_BUFFER_OVERFLOW)
                && ret > len
                && ret < 1 << 20
            {
                buf = vec![0u64; (ret as usize).div_ceil(8) + 1];
                continue;
            }
            if status < 0 {
                return String::new();
            }
            let us = &*(buf.as_ptr() as *const nt::UnicodeString);
            // The string must live inside our buffer.
            let start = buf.as_ptr() as usize;
            let end = start + buf.len() * 8;
            let p = us.buffer as usize;
            if p < start || p + us.length as usize > end {
                return String::new();
            }
            return us.to_string_lossy();
        }
        String::new()
    }
}

fn query_priority(pid: u32) -> Option<Priority> {
    unsafe {
        let h = Handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let class = GetPriorityClass(h.raw());
        Some(match class {
            c if c == IDLE_PRIORITY_CLASS.0 => Priority::Idle,
            c if c == BELOW_NORMAL_PRIORITY_CLASS.0 => Priority::BelowNormal,
            c if c == NORMAL_PRIORITY_CLASS.0 => Priority::Normal,
            c if c == ABOVE_NORMAL_PRIORITY_CLASS.0 => Priority::AboveNormal,
            c if c == HIGH_PRIORITY_CLASS.0 => Priority::High,
            c if c == REALTIME_PRIORITY_CLASS.0 => Priority::Realtime,
            _ => return None,
        })
    }
}

/// Is "efficiency mode" (EcoQoS power throttling) enabled for the process?
fn query_efficiency(pid: u32) -> bool {
    let Some(get_process_information) = kernel32_compat().get_process_information else {
        return false;
    };
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let h = Handle(h);
        let mut state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: 0,
            StateMask: 0,
        };
        get_process_information(
            h.raw(),
            ProcessPowerThrottling,
            &mut state as *mut _ as *mut c_void,
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
        .as_bool()
            && state.StateMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0
    }
}

// ---------------------------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------------------------

fn open(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> Result<Handle, String> {
    unsafe { OpenProcess(access, false, pid) }
        .map(Handle)
        .map_err(|e| err_msg(&e))
}

pub fn terminate(pid: u32) -> Result<(), String> {
    let h = open(pid, PROCESS_TERMINATE)?;
    unsafe { TerminateProcess(h.raw(), 1) }.map_err(|e| err_msg(&e))
}

/// End a process and all of its descendants (children first).
pub fn terminate_tree(root: u32, procs: &[Proc]) -> Result<(), String> {
    let mut order: Vec<u32> = Vec::new();
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        if order.contains(&pid) {
            continue;
        }
        order.push(pid);
        let parent_ct = procs
            .iter()
            .find(|p| p.pid == pid)
            .map(|p| p.create_time)
            .unwrap_or(0);
        for child in procs
            .iter()
            .filter(|p| p.ppid == pid && p.pid != pid && p.pid > 4)
        {
            // A child cannot be older than its parent (guards against pid reuse).
            if child.create_time >= parent_ct {
                stack.push(child.pid);
            }
        }
    }
    let mut first_err = None;
    for pid in order.iter().rev() {
        if let Err(e) = terminate(*pid)
            && *pid == root
        {
            first_err = Some(e);
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

pub fn set_priority(pid: u32, priority: Priority) -> Result<(), String> {
    let class = match priority {
        Priority::Idle => IDLE_PRIORITY_CLASS,
        Priority::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
        Priority::Normal => NORMAL_PRIORITY_CLASS,
        Priority::AboveNormal => ABOVE_NORMAL_PRIORITY_CLASS,
        Priority::High => HIGH_PRIORITY_CLASS,
        Priority::Realtime => REALTIME_PRIORITY_CLASS,
        Priority::Unknown => return Err("unknown priority".into()),
    };
    let h = open(pid, PROCESS_SET_INFORMATION)?;
    unsafe { SetPriorityClass(h.raw(), class) }.map_err(|e| err_msg(&e))
}

pub fn get_affinity(pid: u32) -> Result<Affinity, String> {
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let (mut process, mut system) = (0usize, 0usize);
    unsafe { GetProcessAffinityMask(h.raw(), &mut process, &mut system) }
        .map_err(|e| err_msg(&e))?;
    Ok(Affinity {
        process: process as u64,
        system: system as u64,
    })
}

pub fn set_affinity(pid: u32, mask: u64) -> Result<(), String> {
    if mask == 0 {
        return Err(crate::i18n::tr("At least one processor must be selected.").into());
    }
    let h = open(pid, PROCESS_SET_INFORMATION)?;
    unsafe { SetProcessAffinityMask(h.raw(), mask as usize) }.map_err(|e| err_msg(&e))
}

/// Turn efficiency mode (EcoQoS + low priority) on or off, like Task Manager does.
pub fn set_efficiency(pid: u32, on: bool) -> Result<(), String> {
    let h = open(pid, PROCESS_SET_INFORMATION)?;
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if on {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
    };
    unsafe {
        if let Some(set_process_information) = kernel32_compat().set_process_information
            && !set_process_information(
                h.raw(),
                ProcessPowerThrottling,
                &state as *const _ as *const c_void,
                size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
            .as_bool()
        {
            return Err(err_msg(&windows::core::Error::from_thread()));
        }
        SetPriorityClass(
            h.raw(),
            if on {
                IDLE_PRIORITY_CLASS
            } else {
                NORMAL_PRIORITY_CLASS
            },
        )
        .map_err(|e| err_msg(&e))
    }
}

pub fn suspend(pid: u32) -> Result<(), String> {
    let h = open(pid, PROCESS_SUSPEND_RESUME)?;
    let status = unsafe { nt::NtSuspendProcess(h.raw()) };
    if status < 0 {
        Err(format!("NtSuspendProcess failed (0x{:08X})", status as u32))
    } else {
        Ok(())
    }
}

pub fn resume(pid: u32) -> Result<(), String> {
    let h = open(pid, PROCESS_SUSPEND_RESUME)?;
    let status = unsafe { nt::NtResumeProcess(h.raw()) };
    if status < 0 {
        Err(format!("NtResumeProcess failed (0x{:08X})", status as u32))
    } else {
        Ok(())
    }
}

/// Write a full memory dump to the user's temp folder. Returns the file path.
pub fn create_dump(pid: u32, name: &str) -> Result<String, String> {
    let h = open(
        pid,
        PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_DUP_HANDLE,
    )?;
    let stem = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
        .unwrap_or(name);
    let stem: String = stem
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || "-_. ".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let dir = std::env::temp_dir();
    let mut path = dir.join(format!("{stem}.DMP"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{stem} ({n}).DMP"));
        n += 1;
    }
    let path_str = path.to_string_lossy().to_string();
    let wpath = wide(&path_str);
    unsafe {
        let file = CreateFileW(
            pcwstr(&wpath),
            GENERIC_WRITE.0,
            FILE_SHARE_MODE(0),
            None,
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .map_err(|e| err_msg(&e))?;
        let file = Handle(file);
        let result = MiniDumpWriteDump(
            h.raw(),
            pid,
            file.raw(),
            MiniDumpWithFullMemory
                | MiniDumpWithHandleData
                | MiniDumpWithUnloadedModules
                | MiniDumpWithFullMemoryInfo
                | MiniDumpWithThreadInfo,
            None,
            None,
            None,
        );
        drop(file);
        match result {
            Ok(()) => Ok(path_str),
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                Err(err_msg(&e))
            }
        }
    }
}

/// Enable a privilege (e.g. `SeDebugPrivilege`) in our own token. Only succeeds when elevated.
pub fn enable_privilege(name: &str) -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
        .is_err()
        {
            return false;
        }
        let token = Handle(token);
        let mut luid = LUID::default();
        let wname = wide(name);
        if LookupPrivilegeValueW(PCWSTR::null(), pcwstr(&wname), &mut luid).is_err() {
            return false;
        }
        let tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        AdjustTokenPrivileges(token.raw(), false, Some(&tp), 0, None, None).is_ok()
            && GetLastError() != ERROR_NOT_ALL_ASSIGNED
    }
}

/// Is the current process running elevated (as administrator)?
pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let token = Handle(token);
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret = 0u32;
        GetTokenInformation(
            token.raw(),
            TokenElevation,
            Some(&mut elev as *mut _ as *mut c_void),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        )
        .is_ok()
            && elev.TokenIsElevated != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_pe_machine_types_to_arch() {
        assert_eq!(arch_from_machine(IMAGE_FILE_MACHINE_AMD64), Arch::X64);
        assert_eq!(arch_from_machine(IMAGE_FILE_MACHINE_I386), Arch::X86);
        assert_eq!(arch_from_machine(IMAGE_FILE_MACHINE_ARM64), Arch::Arm64);
        assert_eq!(arch_from_machine(IMAGE_FILE_MACHINE_ARMNT), Arch::Arm);
        assert_eq!(arch_from_machine(IMAGE_FILE_MACHINE_UNKNOWN), Arch::Unknown);
    }

    #[test]
    fn queries_current_process_architecture() {
        let arch = query_process_arch(unsafe { GetCurrentProcess() });
        #[cfg(target_arch = "x86_64")]
        assert_eq!(arch, Arch::X64);
        #[cfg(target_arch = "aarch64")]
        assert_eq!(arch, Arch::Arm64);
        #[cfg(target_arch = "x86")]
        assert_eq!(arch, Arch::X86);
    }
}
