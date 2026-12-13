//! Match Antigravity's own IPv4 listeners to its command line without starting a process.
use super::Sensitive;
use std::{ffi::c_void, mem::size_of, ptr::null_mut};
use windows::{
    core::PWSTR,
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::{
            Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW,
                PROCESSENTRY32W, TH32CS_SNAPPROCESS},
            Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION},
        },
    },
};

#[link(name = "iphlpapi")]
extern "system" {
    fn GetExtendedTcpTable(buf: *mut c_void, size: *mut u32, sort: i32, af: u32, table: u32,
        reserved: u32) -> u32;
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationProcess(process: HANDLE, class: u32, info: *mut c_void, len: u32,
        returned: *mut u32) -> i32;
}

struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } }
}

fn target(name: &[u16]) -> bool {
    ["language_server_windows_x64.exe", "agy.exe"].iter().any(|s| {
        name.len() == s.len() && name.iter().zip(s.bytes()).all(|(&w, c)|
            w <= 127 && (w as u8).eq_ignore_ascii_case(&c))
    })
}

fn processes(mut found: impl FnMut(u32) -> bool) -> bool {
    unsafe {
        let Ok(handle) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return false };
        let snapshot = Owned(handle);
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut next = Process32FirstW(snapshot.0, &mut entry);
        while next.is_ok() {
            let end = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            if target(&entry.szExeFile[..end]) && found(entry.th32ProcessID) { return true; }
            next = Process32NextW(snapshot.0, &mut entry);
        }
        false
    }
}

pub(super) fn running() -> bool { processes(|_| true) }

// Verify the image again after opening the PID, which may have been reused since the snapshot.
fn open_target(pid: u32) -> Option<Owned> {
    let handle = Owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? });
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    unsafe { QueryFullProcessImageNameW(handle.0, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut len).ok()?; }
    let name = path.get(..len as usize)?.rsplit(|&c| c == 92 || c == 47).next()?;
    target(name).then_some(handle)
}

fn listeners() -> Option<Vec<u32>> {
    const INSUFFICIENT_BUFFER: u32 = 122;
    let mut size = 0;
    // AF_INET, TCP_TABLE_OWNER_PID_LISTENER. The table can grow between calls.
    let query = |ptr, len: &mut u32| unsafe { GetExtendedTcpTable(ptr, len, 0, 2, 3, 0) };
    if query(null_mut(), &mut size) != INSUFFICIENT_BUFFER { return None; }
    for _ in 0..3 {
        if !(4..=4 * 1024 * 1024).contains(&size) { return None; }
        let mut table = vec![0u32; (size as usize).div_ceil(4)];
        match query(table.as_mut_ptr().cast(), &mut size) {
            0 => return Some(table),
            INSUFFICIENT_BUFFER => continue,
            _ => return None,
        }
    }
    None
}

fn ports(table: &[u32], pid: u32) -> Vec<u16> {
    // MIB_TCPTABLE_OWNER_PID starts with a count followed by six DWORDs per row.
    const LOCAL: u32 = u32::from_ne_bytes([127, 0, 0, 1]);
    let Some((&count, rows)) = table.split_first() else { return Vec::new() };
    if count as usize > rows.len() / 6 { return Vec::new(); }
    let entries = rows.chunks_exact(6).take(count as usize).filter(|r| r[0] == 2);
    let mut ports = Vec::new();
    for row in entries.clone().filter(|r| r[1] == LOCAL && r[5] == pid) {
        let port = row[2] as u16;
        if port != 0 && !entries.clone().any(|r| matches!(r[1], LOCAL | 0) && r[2] as u16 == port && r[5] != pid) {
            ports.push(u16::from_be(port));
        }
    }
    ports.sort_unstable();
    ports.dedup();
    ports
}

#[repr(C)]
struct UnicodeString { length: u16, maximum: u16, buffer: *const u16 }

fn command_line(storage: &mut [usize], handle: HANDLE) -> Option<&[u16]> {
    let len = std::mem::size_of_val(storage) as u32;
    let mut written = 0;
    // ProcessCommandLineInformation returns a UNICODE_STRING pointing inside this same allocation.
    let rc = unsafe { NtQueryInformationProcess(handle, 60, storage.as_mut_ptr().cast(), len, &mut written) };
    if rc != 0 || written > len || (written as usize) < size_of::<UnicodeString>() { return None; }
    let base = storage.as_ptr().cast::<u8>();
    let s = unsafe { &*base.cast::<UnicodeString>() };
    let offset = (s.buffer as usize).checked_sub(base as usize)?;
    if offset < size_of::<UnicodeString>() || offset % 2 != 0 || s.length % 2 != 0
        || s.length > s.maximum || offset.checked_add(s.length as usize)? > written as usize { return None; }
    Some(unsafe { std::slice::from_raw_parts(base.add(offset).cast(), s.length as usize / 2) })
}

fn unquote(word: &[u16]) -> &[u16] {
    match word {
        [q @ (34 | 39), value @ .., end] if q == end => value,
        _ => word,
    }
}

fn csrf(command: &[u16]) -> Option<&[u16]> {
    let flag = windows::core::w!("--csrf_token");
    let flag = unsafe { flag.as_wide() };
    let mut quote = None;
    let mut escaped = false;
    let mut words = command.split(|&ch| {
        if !escaped && (ch == 34 || ch == 39) {
            if quote == Some(ch) { quote = None; } else if quote.is_none() { quote = Some(ch); }
        }
        escaped = ch == 92 && !escaped;
        quote.is_none() && matches!(ch, 9 | 10 | 13 | 32)
    }).filter(|v| !v.is_empty()).map(unquote);
    while let Some(arg) = words.next() {
        if arg == [45, 45] { break; }
        let Some(rest) = arg.strip_prefix(flag) else { continue };
        let value = match rest {
            [] => words.next()?,
            [61, tail @ ..] => unquote(tail),
            _ => continue,
        };
        return (!value.is_empty() && !value.starts_with(&[45, 45]) && value.iter().all(|c|
            (33..=126).contains(c) && !matches!(*c, 34 | 39))).then_some(value);
    }
    None
}

pub(super) fn visit(mut f: impl FnMut(u16, Option<&[u16]>) -> bool) -> bool {
    let mut targets = Vec::new();
    processes(|pid| {
        if let Some(handle) = open_target(pid) { targets.push((pid, handle)); }
        false
    });
    if targets.is_empty() { return false; }
    let Some(table) = listeners() else { return true };
    for (pid, process) in targets {
        let ports = ports(&table, pid);
        if ports.is_empty() { continue; }
        // UNICODE_STRING has a 16-bit byte length. Preserve native pointer alignment and wipe on drop.
        let mut storage = Sensitive(vec![0usize; (65536 + size_of::<UnicodeString>()).div_ceil(size_of::<usize>())]);
        let value = command_line(&mut storage.0, process.0).and_then(csrf);
        if ports.into_iter().any(|port| f(port, value)) { break; }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exact_target_names_and_unambiguous_loopback_listeners_match() {
        let matches = |s: &str| target(&s.encode_utf16().collect::<Vec<_>>());
        assert!(matches("language_server_windows_x64.exe") && matches("AGY.EXE"));
        assert!(!matches("other-agy.exe") && !matches("agy.cmd"));
        let mut table = vec![7];
        let local = u32::from_ne_bytes([127, 0, 0, 1]);
        for (state, ip, port, pid) in [(2, local, 443u16, 1), (2, local, 52000, 1), (2, 0, 52000, 2),
            (2, 0, 52001, 1), (2, local, 52002, 2), (5, local, 52003, 1), (2, local, 52004, 1)] {
            table.extend([state, ip, u32::from(port.to_be()) | 0xabcd0000, 0, 0, pid]);
        }
        assert_eq!(ports(&table, 1), [443, 52004]);
        assert!(ports(&table[..5], 1).is_empty());
    }

    #[test]
    fn csrf_accepts_separate_and_equals_forms_only_as_arguments() {
        for command in [r#""C:\App Dir\agy.exe" --csrf_token sample"#,
            r#"agy.exe --csrf_token="sample""#, r#"agy.exe "--csrf_token=sample""#] {
            let input: Vec<_> = command.encode_utf16().collect();
            assert_eq!(csrf(&input), Some("sample".encode_utf16().collect::<Vec<_>>().as_slice()));
        }
        for command in ["agy.exe --csrf_token", "agy.exe --csrf_token --port", "agy.exe --csrf_token_v2=bad",
            "agy.exe --note \"--csrf_token bad\"", "agy.exe --csrf_token=\"bad\r\nheader\""] {
            assert!(csrf(&command.encode_utf16().collect::<Vec<_>>()).is_none());
        }
    }
}
