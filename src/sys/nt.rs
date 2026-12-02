//! Native API (ntdll) declarations that the `windows` crate does not expose in a convenient form.

use std::ffi::c_void;
use windows::Win32::Foundation::HANDLE;

windows::core::link!("ntdll.dll" "system" fn NtQuerySystemInformation(class: u32, info: *mut c_void, len: u32, ret_len: *mut u32) -> i32);
windows::core::link!("ntdll.dll" "system" fn NtQueryInformationProcess(process: HANDLE, class: u32, info: *mut c_void, len: u32, ret_len: *mut u32) -> i32);
windows::core::link!("ntdll.dll" "system" fn NtSuspendProcess(process: HANDLE) -> i32);
windows::core::link!("ntdll.dll" "system" fn NtResumeProcess(process: HANDLE) -> i32);
windows::core::link!("powrprof.dll" "system" fn CallNtPowerInformation(level: u32, input: *const c_void, input_len: u32, output: *mut c_void, output_len: u32) -> i32);

pub const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
pub const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023u32 as i32;
pub const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005u32 as i32;

pub const SYSTEM_PROCESS_INFORMATION: u32 = 5;
pub const SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION: u32 = 8;
pub const SYSTEM_MEMORY_LIST_INFORMATION: u32 = 80;

pub const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
pub const POWER_PROCESSOR_INFORMATION: u32 = 11;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UnicodeString {
    pub length: u16,
    pub maximum_length: u16,
    pub buffer: *const u16,
}

impl UnicodeString {
    /// # Safety
    /// `buffer` must be valid for `length` bytes.
    pub unsafe fn to_string_lossy(self) -> String {
        if self.buffer.is_null() || self.length == 0 {
            return String::new();
        }
        // Read byte-wise: the buffer is not guaranteed to be 2-byte aligned on every implementation.
        unsafe {
            let bytes =
                std::slice::from_raw_parts(self.buffer as *const u8, self.length as usize & !1);
            let words: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16_lossy(&words)
        }
    }
}

/// `SYSTEM_PROCESS_INFORMATION` as returned by `NtQuerySystemInformation(SystemProcessInformation)`.
#[repr(C)]
pub struct SystemProcessInformation {
    pub next_entry_offset: u32,
    pub number_of_threads: u32,
    pub working_set_private_size: i64,
    pub hard_fault_count: u32,
    pub number_of_threads_high_watermark: u32,
    pub cycle_time: u64,
    pub create_time: i64,
    pub user_time: i64,
    pub kernel_time: i64,
    pub image_name: UnicodeString,
    pub base_priority: i32,
    pub unique_process_id: usize,
    pub inherited_from_unique_process_id: usize,
    pub handle_count: u32,
    pub session_id: u32,
    pub unique_process_key: usize,
    pub peak_virtual_size: usize,
    pub virtual_size: usize,
    pub page_fault_count: u32,
    pub peak_working_set_size: usize,
    pub working_set_size: usize,
    pub quota_peak_paged_pool_usage: usize,
    pub quota_paged_pool_usage: usize,
    pub quota_peak_non_paged_pool_usage: usize,
    pub quota_non_paged_pool_usage: usize,
    pub pagefile_usage: usize,
    pub peak_pagefile_usage: usize,
    pub private_page_count: usize,
    pub read_operation_count: i64,
    pub write_operation_count: i64,
    pub other_operation_count: i64,
    pub read_transfer_count: i64,
    pub write_transfer_count: i64,
    pub other_transfer_count: i64,
}

/// `SYSTEM_THREAD_INFORMATION`, an array of which follows every process entry.
#[repr(C)]
pub struct SystemThreadInformation {
    pub kernel_time: i64,
    pub user_time: i64,
    pub create_time: i64,
    pub wait_time: u32,
    pub start_address: usize,
    pub client_id: [usize; 2],
    pub priority: i32,
    pub base_priority: i32,
    pub context_switches: u32,
    pub thread_state: u32,
    pub wait_reason: u32,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<SystemProcessInformation>() == 256);
    assert!(std::mem::size_of::<SystemThreadInformation>() == 80);
};

/// `SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION` (one per logical processor).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ProcessorPerformance {
    pub idle_time: i64,
    pub kernel_time: i64,
    pub user_time: i64,
    pub dpc_time: i64,
    pub interrupt_time: i64,
    pub interrupt_count: u32,
}

/// `SYSTEM_MEMORY_LIST_INFORMATION`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MemoryListInformation {
    pub zero_page_count: usize,
    pub free_page_count: usize,
    pub modified_page_count: usize,
    pub modified_no_write_page_count: usize,
    pub bad_page_count: usize,
    pub page_count_by_priority: [usize; 8],
    pub repurposed_pages_by_priority: [usize; 8],
    pub modified_page_count_page_file: usize,
}

/// `PROCESSOR_POWER_INFORMATION` (one per logical processor, via `CallNtPowerInformation`).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ProcessorPowerInformation {
    pub number: u32,
    pub max_mhz: u32,
    pub current_mhz: u32,
    pub mhz_limit: u32,
    pub max_idle_state: u32,
    pub current_idle_state: u32,
}

const _: () = {
    assert!(std::mem::size_of::<ProcessorPowerInformation>() == 24);
};
