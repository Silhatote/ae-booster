//! The few Windows calls the engine needs, all open to a normal user: the Steam folder in the
//! registry, the process list, a process's executable path and its end, the TCP table, the process
//! in front and whether one has a window, the local time. Nothing here opens the game's memory or
//! changes anything on the system.

use std::net::SocketAddr;
use std::path::PathBuf;

/// A running process: its id and, when Windows tells, its executable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub exe: Option<PathBuf>,
}

#[cfg(windows)]
mod ffi {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Default)]
    pub struct SystemTime {
        pub year: u16,
        pub month: u16,
        pub day_of_week: u16,
        pub day: u16,
        pub hour: u16,
        pub minute: u16,
        pub second: u16,
        pub milliseconds: u16,
    }

    #[link(name = "advapi32")]
    extern "system" {
        pub fn RegGetValueW(
            hkey: isize,
            sub_key: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            size: *mut u32,
        ) -> i32;
    }

    #[link(name = "iphlpapi")]
    extern "system" {
        pub fn GetExtendedTcpTable(
            table: *mut c_void,
            size: *mut u32,
            order: i32,
            family: u32,
            class: i32,
            reserved: u32,
        ) -> u32;
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn GetForegroundWindow() -> *mut c_void;
        pub fn GetWindowThreadProcessId(window: *mut c_void, pid: *mut u32) -> u32;
        pub fn AllowSetForegroundWindow(pid: u32) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn QueryFullProcessImageNameW(
            process: *mut c_void,
            flags: u32,
            name: *mut u16,
            size: *mut u32,
        ) -> i32;
        pub fn GetLocalTime(time: *mut SystemTime);
    }
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn reg_string(root: isize, key: &str, value: &str) -> Option<String> {
    const RRF_RT_REG_SZ: u32 = 0x2;
    let key = wide(key);
    let value = wide(value);
    let mut buf = vec![0u16; 2048];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: the strings are null-terminated and live through the call; the buffer's size is
    // passed in bytes.
    let r = unsafe {
        ffi::RegGetValueW(
            root,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if r != 0 {
        return None;
    }
    let len = (size as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]);
    let s = s.trim_end_matches('\0').trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Where Steam is installed.
#[cfg(windows)]
pub fn steam_path() -> Option<PathBuf> {
    const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
    const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
    if let Some(test) = crate::test_mode::folder() {
        return Some(test.join("steam"));
    }
    reg_string(HKEY_CURRENT_USER, "Software\\Valve\\Steam", "SteamPath")
        .or_else(|| {
            reg_string(
                HKEY_LOCAL_MACHINE,
                "SOFTWARE\\WOW6432Node\\Valve\\Steam",
                "InstallPath",
            )
        })
        .or_else(|| reg_string(HKEY_LOCAL_MACHINE, "SOFTWARE\\Valve\\Steam", "InstallPath"))
        .map(|s| PathBuf::from(s.replace('/', "\\")))
}

#[cfg(not(windows))]
pub fn steam_path() -> Option<PathBuf> {
    None
}

/// The first process with this executable name.
#[cfg(windows)]
pub fn find_process(exe: &str) -> Option<ProcessInfo> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    // SAFETY: plain Toolhelp walk with a sized entry; the snapshot is closed at the end.
    let pid = unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = None;
        let mut ok = Process32FirstW(snap, &mut entry).is_ok();
        while ok {
            let raw = &entry.szExeFile;
            let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
            if String::from_utf16_lossy(&raw[..end]).eq_ignore_ascii_case(exe) {
                found = Some(entry.th32ProcessID);
                break;
            }
            ok = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }?;
    Some(ProcessInfo {
        pid,
        exe: image_path(pid),
    })
}

#[cfg(not(windows))]
pub fn find_process(_exe: &str) -> Option<ProcessInfo> {
    None
}

/// The executable of a process (only "query limited information" access, which Windows gives
/// a normal user for their own processes).
#[cfg(windows)]
fn image_path(pid: u32) -> Option<PathBuf> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: the handle is opened and closed here; the buffer's length is passed in chars.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        let ok = ffi::QueryFullProcessImageNameW(handle.0, 0, buf.as_mut_ptr(), &mut len) != 0;
        let _ = CloseHandle(handle);
        (ok && len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

/// A process to wait for. (What is opened here allows waiting and nothing else.)
#[cfg(windows)]
pub struct Running(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Running {
    pub fn open(pid: u32) -> Option<Self> {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
        // SAFETY: an id and no pointers; the handle is closed when this is dropped.
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.ok().map(Self)
    }

    /// Waits for it to end, for this long at most. Returns whether it did.
    pub fn ends_within(&self, limit: std::time::Duration) -> bool {
        use windows::Win32::Foundation::WAIT_TIMEOUT;
        use windows::Win32::System::Threading::WaitForSingleObject;
        // SAFETY: the handle is open for as long as this lives.
        unsafe { WaitForSingleObject(self.0, limit.as_millis() as u32) != WAIT_TIMEOUT }
    }
}

#[cfg(windows)]
impl Drop for Running {
    fn drop(&mut self) {
        // SAFETY: opened in `open`, closed once.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// The process whose window is in front (`None` for a moment while Windows switches windows).
#[cfg(windows)]
pub fn front_process() -> Option<u32> {
    let mut pid = 0;
    // SAFETY: the id is written into a local; a null window is checked before it is used.
    unsafe {
        let window = ffi::GetForegroundWindow();
        if !window.is_null() {
            ffi::GetWindowThreadProcessId(window, &mut pid);
        }
    }
    (pid != 0).then_some(pid)
}

#[cfg(not(windows))]
pub fn front_process() -> Option<u32> {
    None
}

/// Does a process have a window, in front, behind others or minimized?
#[cfg(windows)]
pub fn has_window(pid: u32) -> bool {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
    };

    struct Search {
        pid: u32,
        found: bool,
    }
    unsafe extern "system" fn look(window: HWND, search: LPARAM) -> BOOL {
        let mut pid = 0;
        // SAFETY: the pointer is the one given to EnumWindows below, which lives through it.
        unsafe {
            let search = &mut *(search.0 as *mut Search);
            GetWindowThreadProcessId(window, Some(&mut pid));
            search.found = pid == search.pid && IsWindowVisible(window).as_bool();
            (!search.found).into()
        }
    }
    let mut search = Search { pid, found: false };
    // SAFETY: `search` lives through the call, the only one that uses the pointer.
    unsafe {
        // (It calls stopping halfway an error.)
        let _ = EnumWindows(Some(look), LPARAM(&raw mut search as isize));
    }
    search.found
}

/// Lets a process this one just started put its window in front.
#[cfg(windows)]
pub fn let_take_front(pid: u32) {
    // SAFETY: a process id and no pointers; without the right to do it, it does nothing.
    unsafe {
        ffi::AllowSetForegroundWindow(pid);
    }
}

#[cfg(not(windows))]
pub fn let_take_front(_pid: u32) {}

/// The remote ends of the established TCP connections a process owns (IPv4 and IPv6). Read
/// from the system's TCP table, which needs no administrator rights.
#[cfg(windows)]
pub fn tcp_endpoints(pid: u32) -> Vec<SocketAddr> {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    const AF_INET: u32 = 2;
    const AF_INET6: u32 = 23;
    const ESTABLISHED: u32 = 5;
    let mut out = Vec::new();
    let dword = |b: &[u8], at: usize| u32::from_ne_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    // Ports are in network byte order in the low 16 bits.
    let port = |raw: u32| u16::from_be((raw & 0xffff) as u16);

    if let Some(table) = tcp_table(AF_INET) {
        let b = bytes(&table);
        // MIB_TCPROW_OWNER_PID: state, local addr, local port, remote addr, remote port, pid.
        const ROW: usize = 24;
        let n = dword(b, 0) as usize;
        for i in 0..n {
            let at = 4 + i * ROW;
            if at + ROW > b.len() {
                break;
            }
            if dword(b, at) == ESTABLISHED && dword(b, at + 20) == pid {
                let ip = Ipv4Addr::from(dword(b, at + 12).to_ne_bytes());
                out.push(SocketAddr::new(IpAddr::V4(ip), port(dword(b, at + 16))));
            }
        }
    }
    if let Some(table) = tcp_table(AF_INET6) {
        let b = bytes(&table);
        // MIB_TCP6ROW_OWNER_PID: local addr[16], scope, local port, remote addr[16], scope,
        // remote port, state, pid.
        const ROW: usize = 56;
        let n = dword(b, 0) as usize;
        for i in 0..n {
            let at = 4 + i * ROW;
            if at + ROW > b.len() {
                break;
            }
            if dword(b, at + 48) == ESTABLISHED && dword(b, at + 52) == pid {
                let mut addr = [0u8; 16];
                addr.copy_from_slice(&b[at + 24..at + 40]);
                let ip = Ipv6Addr::from(addr);
                let ip = match ip.to_ipv4_mapped() {
                    Some(v4) => IpAddr::V4(v4),
                    None => IpAddr::V6(ip),
                };
                out.push(SocketAddr::new(ip, port(dword(b, at + 44))));
            }
        }
    }
    out
}

#[cfg(not(windows))]
pub fn tcp_endpoints(_pid: u32) -> Vec<SocketAddr> {
    Vec::new()
}

#[cfg(windows)]
fn bytes(v: &[u32]) -> &[u8] {
    // SAFETY: a u32 slice viewed as bytes (same memory, 4x the length, alignment 1 ≤ 4).
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), std::mem::size_of_val(v)) }
}

/// The TCP table with owning process ids (u32-aligned buffer).
#[cfg(windows)]
fn tcp_table(family: u32) -> Option<Vec<u32>> {
    const TCP_TABLE_OWNER_PID_CONNECTIONS: i32 = 4;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    let mut size = 0u32;
    // SAFETY: a size query (null table).
    unsafe {
        ffi::GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            family,
            TCP_TABLE_OWNER_PID_CONNECTIONS,
            0,
        );
    }
    for _ in 0..5 {
        let mut buf = vec![0u32; size as usize / 4 + 1024];
        let mut len = (buf.len() * 4) as u32;
        // SAFETY: the buffer's size is passed in bytes; the table is written into it.
        let r = unsafe {
            ffi::GetExtendedTcpTable(
                buf.as_mut_ptr().cast(),
                &mut len,
                0,
                family,
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        match r {
            0 => return Some(buf),
            ERROR_INSUFFICIENT_BUFFER => size = len,
            _ => return None,
        }
    }
    None
}

/// The local date and time: (year, month, day, hour, minute, second).
#[cfg(windows)]
pub fn local_time() -> (u16, u16, u16, u16, u16, u16) {
    let mut t = ffi::SystemTime::default();
    // SAFETY: fills a local struct.
    unsafe { ffi::GetLocalTime(&mut t) };
    (t.year, t.month, t.day, t.hour, t.minute, t.second)
}

#[cfg(not(windows))]
pub fn local_time() -> (u16, u16, u16, u16, u16, u16) {
    let s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    (1970, 1, 1, (s / 3600 % 24) as u16, (s / 60 % 60) as u16, (s % 60) as u16)
}

/// "14:01:05".
pub fn clock() -> String {
    let (_, _, _, h, m, s) = local_time();
    format!("{h:02}:{m:02}:{s:02}")
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn reads_own_process_and_tcp_table() {
        // This test binary itself is a process; the TCP table call must work without admin.
        let me = std::env::current_exe().unwrap();
        let name = me.file_name().unwrap().to_string_lossy().to_string();
        let p = find_process(&name).expect("own process");
        assert!(p.exe.is_some());
        // Open a connection to ourselves and see it in the table.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let _client = std::net::TcpStream::connect(addr).unwrap();
        let _server = listener.accept().unwrap();
        let own = tcp_endpoints(std::process::id());
        assert!(own.contains(&addr), "{own:?} should contain {addr}");
    }
}
