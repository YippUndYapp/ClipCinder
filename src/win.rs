//! All direct Windows API calls live here.

use crate::i18n::t;
use std::ffi::c_void;
use std::os::windows::io::AsRawHandle;
use std::ptr::{null, null_mut};

use windows_sys::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
use windows_sys::Win32::Foundation::STATUS_INFO_LENGTH_MISMATCH;
use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, SYSTEMTIME};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, ReleaseDC,
};
use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT, SND_SYNC};
use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegDeleteKeyValueW,
    RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, RegSetKeyValueW,
};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::System::Threading::{
    CreateMutexW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::System::WindowsProgramming::SYSTEM_PROCESS_INFORMATION;
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, SHDefExtractIconW,
    SHFILEOPSTRUCTW, SHFileOperationW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, EnumWindows, FindWindowW, GetClientRect, GetWindowThreadProcessId, IsIconic, IsWindow, GetForegroundWindow, GetIconInfo, GetSystemMetrics, HICON, ICONINFO, IsWindowVisible,
    MONITORINFOF_PRIMARY, SM_CMONITORS, SW_HIDE, SW_RESTORE, SetForegroundWindow, ShowWindow,
};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn narrow(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

pub struct Process {
    pub pid: u32,
    pub parent: u32,
    /// File name only, e.g. `Discord.exe`.
    pub exe: String,
}

/// One call into the kernel: a Toolhelp snapshot takes twice as long, and this runs all day.
pub fn processes() -> Vec<Process> {
    // `u64` keeps the entries aligned. The kernel says how much it needs when this is too small.
    let mut buffer = vec![0u64; 1 << 17];
    loop {
        let mut needed = 0u32;
        // SAFETY: the length passed matches the buffer.
        let status = unsafe {
            let size = (buffer.len() * 8) as u32;
            NtQuerySystemInformation(SystemProcessInformation, buffer.as_mut_ptr().cast(), size, &mut needed)
        };
        match status {
            0 => break,
            STATUS_INFO_LENGTH_MISMATCH => buffer.resize(needed as usize / 8 + 4096, 0),
            _ => return Vec::new(),
        }
    }
    let mut list = Vec::new();
    let mut at = buffer.as_ptr().cast::<u8>();
    loop {
        // SAFETY: the kernel filled a chain of entries inside `buffer`; each names the next by its offset,
        // and a name points into the same buffer.
        unsafe {
            let entry = &*at.cast::<SYSTEM_PROCESS_INFORMATION>();
            let name = &entry.ImageName;
            let exe = match name.Buffer.is_null() {
                true => String::new(),
                false => String::from_utf16_lossy(std::slice::from_raw_parts(name.Buffer, name.Length as usize / 2)),
            };
            // `Reserved2` is the id of the process that started this one.
            list.push(Process {
                pid: entry.UniqueProcessId as usize as u32,
                parent: entry.Reserved2 as usize as u32,
                exe,
            });
            if entry.NextEntryOffset == 0 {
                return list;
            }
            at = at.add(entry.NextEntryOffset as usize);
        }
    }
}

/// Full path of a running program. Uses the least privileged access, which anti-cheat tools permit.
pub fn process_path(pid: u32) -> Option<String> {
    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    // SAFETY: `length` matches the buffer and the handle is closed again.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut length);
        CloseHandle(handle);
        (ok != 0).then(|| String::from_utf16_lossy(&buffer[..length as usize]))
    }
}

/// The "File description" from an exe's version resource.
pub fn file_description(path: &str) -> Option<String> {
    let path = wide(path);
    // SAFETY: every pointer returned by VerQueryValueW points into `data`, which outlives its use.
    unsafe {
        let size = GetFileVersionInfoSizeW(path.as_ptr(), null_mut());
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        if GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let query = |key: &str| {
            let key = wide(key);
            let mut value: *mut c_void = null_mut();
            let mut length = 0u32;
            let ok = VerQueryValueW(data.as_ptr().cast(), key.as_ptr(), &mut value, &mut length);
            (ok != 0 && length > 0).then_some((value.cast::<u16>(), length as usize))
        };
        let (translation, _) = query("\\VarFileInfo\\Translation")?;
        let (language, codepage) = (*translation, *translation.add(1));
        let (text, length) = query(&format!("\\StringFileInfo\\{language:04x}{codepage:04x}\\FileDescription"))?;
        let name = narrow(std::slice::from_raw_parts(text, length)).trim().to_string();
        (!name.is_empty()).then_some(name)
    }
}

/// An entry of "Apps & features".
pub struct Program {
    pub name: String,
    pub folder: String,
    pub publisher: String,
}

/// What installers have registered, with a known folder.
pub fn installed_programs() -> Vec<Program> {
    const UNINSTALL: &str = "Microsoft\\Windows\\CurrentVersion\\Uninstall";
    let places = [
        (HKEY_LOCAL_MACHINE, format!("SOFTWARE\\{UNINSTALL}")),
        (HKEY_LOCAL_MACHINE, format!("SOFTWARE\\WOW6432Node\\{UNINSTALL}")),
        (HKEY_CURRENT_USER, format!("Software\\{UNINSTALL}")),
    ];
    let mut programs = Vec::new();
    for (root, path) in places {
        for_each_subkey(root, &path, |key, name| {
            let value = |value: &str| read_string(key, name, value);
            if let (Some(display), Some(folder)) = (value("DisplayName"), value("InstallLocation")) {
                let publisher = value("Publisher").unwrap_or_default();
                programs.push(Program { name: display, folder, publisher });
            }
        });
    }
    programs
}

/// Calls `found` with the open key and each name directly below `path`.
fn for_each_subkey(root: HKEY, path: &str, mut found: impl FnMut(HKEY, &[u16])) {
    let path = wide(path);
    // SAFETY: buffer lengths are passed with each call and the key is closed again.
    unsafe {
        let mut key: HKEY = null_mut();
        if RegOpenKeyExW(root, path.as_ptr(), 0, KEY_READ, &mut key) != 0 {
            return;
        }
        for index in 0.. {
            let mut name = [0u16; 256];
            let mut length = name.len() as u32;
            if RegEnumKeyExW(key, index, name.as_mut_ptr(), &mut length, null(), null_mut(), null_mut(), null_mut())
                != 0
            {
                break;
            }
            found(key, &name);
        }
        RegCloseKey(key);
    }
}

fn read_string(key: HKEY, below: &[u16], value: &str) -> Option<String> {
    let value = wide(value);
    let mut data = [0u16; 1024];
    let mut bytes = size_of_val(&data) as u32;
    // SAFETY: `below` and `value` are terminated strings, `bytes` is the size of `data`.
    let code = unsafe {
        let buffer = data.as_mut_ptr().cast();
        RegGetValueW(key, below.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, null_mut(), buffer, &mut bytes)
    };
    (code == 0).then(|| narrow(&data)).filter(|text| !text.is_empty())
}

/// Exe paths Windows itself has recognised as games (the Game Bar's list).
pub fn windows_game_list() -> Vec<String> {
    let mut paths = Vec::new();
    for_each_subkey(HKEY_CURRENT_USER, "System\\GameConfigStore\\Children", |key, name| {
        paths.extend(read_string(key, name, "MatchedExeFullPath"));
    });
    paths
}

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

pub fn autostart_enabled() -> bool {
    let (key, name) = (wide(RUN_KEY), wide("ClipCinder"));
    // SAFETY: only asks whether the value exists.
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), null_mut())
            == 0
    }
}

pub fn set_autostart(enabled: bool) {
    let (key, name) = (wide(RUN_KEY), wide("ClipCinder"));
    // SAFETY: the data pointer and byte count describe `command`.
    unsafe {
        if !enabled {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr());
        } else if let Ok(exe) = std::env::current_exe() {
            let command = wide(&format!("\"{}\" --tray", exe.display()));
            let bytes = size_of_val(command.as_slice()) as u32;
            RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, command.as_ptr().cast(), bytes);
        }
    }
}

/// Year, month, day, hour, minute, second in local time.
pub fn local_time() -> (u16, u16, u16, u16, u16, u16) {
    // SAFETY: GetLocalTime only fills the struct.
    let t = unsafe {
        let mut t: SYSTEMTIME = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    (t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// `2026-12-30 21:14:05`, local time.
pub fn now() -> String {
    let (year, month, day, hour, minute, second) = local_time();
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
}

/// Calls `report` with the code and place when Windows is about to end the program for a fault.
pub fn on_hard_crash(report: fn(u32, usize)) {
    use windows_sys::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, SetUnhandledExceptionFilter};
    static REPORT: std::sync::OnceLock<fn(u32, usize)> = std::sync::OnceLock::new();
    unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: Windows hands over a valid record for the duration of the call.
        if let (Some(report), Some(record)) =
            (REPORT.get(), unsafe { info.as_ref().and_then(|i| i.ExceptionRecord.as_ref()) })
        {
            report(record.ExceptionCode as u32, record.ExceptionAddress as usize);
        }
        // Go on to Windows' own handling.
        0
    }
    if REPORT.set(report).is_ok() {
        // SAFETY: the filter lives as long as the program.
        unsafe { SetUnhandledExceptionFilter(Some(filter)) };
    }
}

/// Ties a child process to this one, so it cannot outlive a crash of ClipCinder.
pub fn kill_with_parent(child: &std::process::Child) {
    use std::sync::OnceLock;
    static JOB: OnceLock<usize> = OnceLock::new();
    // SAFETY: the job handle is created once and intentionally kept until the process ends.
    unsafe {
        let job = *JOB.get_or_init(|| {
            let job = CreateJobObjectW(null(), null());
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            );
            job as usize
        });
        AssignProcessToJobObject(job as _, child.as_raw_handle() as _);
    }
}

/// `false` if ClipCinder is already running; two instances would count playtime twice.
pub fn claim_single_instance() -> bool {
    let name = wide("Local\\ClipCinder.SingleInstance");
    // SAFETY: the mutex handle is kept open for the life of the process on purpose.
    unsafe {
        CreateMutexW(null(), 0, name.as_ptr());
        GetLastError() != ERROR_ALREADY_EXISTS
    }
}

/// Shows or hides the main window from any thread. A hidden egui window does not repaint,
/// so this cannot go through egui.
pub fn set_window_visible(visible: bool) {
    let window = main_window();
    // SAFETY: a null window handle is checked before use.
    unsafe {
        if window.is_null() {
            return;
        }
        ShowWindow(window, if visible { SW_RESTORE } else { SW_HIDE });
        if visible {
            SetForegroundWindow(window);
        }
    }
}

fn main_window() -> windows_sys::Win32::Foundation::HWND {
    // The class is winit's, so a folder window that is also called "ClipCinder" is not hit.
    let (class, title) = (wide("Window Class"), wide("ClipCinder"));
    // SAFETY: both strings end in zero and outlive the call.
    unsafe { FindWindowW(class.as_ptr(), title.as_ptr()) }
}

pub fn monitor_count() -> u32 {
    // SAFETY: takes a constant.
    unsafe { GetSystemMetrics(SM_CMONITORS) }.max(1) as u32
}

/// Whether one of these processes has a window, also a minimised one.
pub fn has_window(pids: &[u32]) -> bool {
    unsafe extern "system" fn look(window: HWND, search: LPARAM) -> BOOL {
        // SAFETY: `search` is the tuple below, which outlives the enumeration.
        let (pids, found) = unsafe { &mut *(search as *mut (&[u32], bool)) };
        let mut area = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: the handle comes from the enumeration and the target is local.
        let big = unsafe {
            IsWindowVisible(window) != 0
                && (IsIconic(window) != 0
                    || (GetClientRect(window, &mut area) != 0 && area.right >= 320 && area.bottom >= 200))
        };
        *found |= big && pids.contains(&window_pid(window as usize));
        1
    }
    let mut search = (pids, false);
    // SAFETY: the callback only runs during this call.
    unsafe { EnumWindows(Some(look), &mut search as *mut (&[u32], bool) as LPARAM) };
    search.1
}

/// The window to record of these programs, with the size of its picture area. `current` is kept
/// while it lasts, unless a larger one comes to the front; else the front one, else the largest.
pub fn game_window(pids: &[u32], current: Option<usize>) -> Option<(usize, (u32, u32))> {
    struct Search<'a> {
        pids: &'a [u32],
        found: Vec<(usize, (u32, u32))>,
    }
    unsafe extern "system" fn look(window: HWND, search: LPARAM) -> BOOL {
        // SAFETY: `search` is the `Search` below, which outlives the enumeration.
        let search = unsafe { &mut *(search as *mut Search) };
        let mut area = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: the handle comes from the enumeration and the target is local.
        let seen = unsafe {
            IsWindowVisible(window) != 0 && IsIconic(window) == 0 && GetClientRect(window, &mut area) != 0
        };
        let size = (area.right.max(0) as u32, area.bottom.max(0) as u32);
        // Anything smaller is a tooltip or a helper, not a game.
        if seen && search.pids.contains(&window_pid(window as usize)) && size.0 >= 320 && size.1 >= 200 {
            search.found.push((window as usize, size));
        }
        1
    }
    let mut search = Search { pids, found: Vec::new() };
    // SAFETY: the callback only runs during this call.
    unsafe { EnumWindows(Some(look), &mut search as *mut Search as LPARAM) };
    let area = |w: &(usize, (u32, u32))| u64::from(w.1.0) * u64::from(w.1.1);
    let with = |handle| search.found.iter().copied().find(|w| Some(w.0) == handle);
    let (kept, front) = (with(current), with(Some(front_window())));
    match (kept, front) {
        // Another game in front, or the same game's bigger window.
        (Some(kept), Some(front))
            if window_pid(front.0) != window_pid(kept.0) || area(&front) > area(&kept) =>
        {
            Some(front)
        }
        _ => kept.or(front).or_else(|| search.found.iter().copied().max_by_key(area)),
    }
}

pub fn window_pid(window: usize) -> u32 {
    let mut pid = 0;
    // SAFETY: any value may be asked about and the target is local.
    unsafe { GetWindowThreadProcessId(window as HWND, &mut pid) };
    pid
}

pub fn minimized(window: usize) -> bool {
    // SAFETY: any value may be asked about.
    unsafe { IsIconic(window as HWND) != 0 }
}

pub fn window_exists(window: usize) -> bool {
    // SAFETY: any value may be asked about.
    unsafe { IsWindow(window as HWND) != 0 }
}

/// Handle and size of the monitor at `index`. The primary one comes first, as in the capture's count.
pub fn monitor(index: u32) -> Option<(usize, (u32, u32))> {
    unsafe extern "system" fn add(monitor: HMONITOR, _: HDC, area: *mut RECT, list: LPARAM) -> BOOL {
        // SAFETY: `list` is the vector below, Windows passes a valid rectangle and `info` says its size.
        unsafe {
            let area = *area;
            let size = ((area.right - area.left) as u32, (area.bottom - area.top) as u32);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            let primary = GetMonitorInfoW(monitor, &mut info) != 0 && info.dwFlags & MONITORINFOF_PRIMARY != 0;
            let list = &mut *(list as *mut Vec<(usize, (u32, u32))>);
            let at = if primary { 0 } else { list.len() };
            list.insert(at, (monitor as usize, size));
        }
        1
    }
    let mut list: Vec<(usize, (u32, u32))> = Vec::new();
    // SAFETY: the callback only runs during this call.
    unsafe { EnumDisplayMonitors(null_mut(), null(), Some(add), &mut list as *mut _ as LPARAM) };
    list.get(index as usize).copied()
}

/// The window the user is looking at; only good for noticing that it changed.
pub fn front_window() -> usize {
    // SAFETY: takes no arguments.
    unsafe { GetForegroundWindow() as usize }
}

/// `true` while the main window is on screen or minimised.
pub fn window_visible() -> bool {
    let window = main_window();
    // SAFETY: a null window handle is checked before use.
    !window.is_null() && unsafe { IsWindowVisible(window) != 0 }
}

/// Moves a file to the recycle bin, so a wrong click can be undone.
pub fn recycle(path: &std::path::Path) -> bool {
    // The list of paths ends with a second zero.
    let mut from = wide(&path.display().to_string());
    from.push(0);
    // SAFETY: `operation` only points at `from`, which outlives the call.
    unsafe {
        let mut operation: SHFILEOPSTRUCTW = std::mem::zeroed();
        operation.wFunc = FO_DELETE;
        operation.pFrom = from.as_ptr();
        operation.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI
            // Ask before deleting for good what does not fit into the bin.
            | FOF_WANTNUKEWARNING) as u16;
        SHFileOperationW(&mut operation) == 0 && operation.fAnyOperationsAborted == 0
    }
}

/// Opens a file or folder with whatever Windows uses for it.
pub fn open(path: &std::path::Path) {
    let _ = std::process::Command::new("explorer").arg(path).spawn();
}

/// Shows a file selected in Explorer.
pub fn reveal(path: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    // Explorer parses its own command line, so the quoting has to be exact.
    let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
}

/// Plays a wave file held in memory, as feedback while a game covers the screen.
/// Windows' and the program's volume are never touched.
pub fn play_wave(wave: Vec<u8>) {
    // Synchronous on its own thread, which keeps the bytes alive exactly as long as they are read.
    std::thread::spawn(move || {
        // SAFETY: with SND_MEMORY the pointer is the file itself, and `wave` outlives the call.
        unsafe { PlaySoundW(wave.as_ptr().cast(), null_mut(), SND_MEMORY | SND_SYNC | SND_NODEFAULT) };
    });
}

/// Where Steam is installed.
pub fn steam_path() -> Option<String> {
    let (key, name) = (wide("Software\\Valve\\Steam"), wide("SteamPath"));
    let mut data = [0u16; 512];
    let mut bytes = size_of_val(&data) as u32;
    // SAFETY: `bytes` is the size of `data`.
    let found = unsafe {
        let out = data.as_mut_ptr().cast();
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, null_mut(), out, &mut bytes)
    };
    (found == 0).then(|| narrow(&data))
}

/// The program's large icon as side length and RGBA.
pub fn exe_icon(path: &str) -> Option<(usize, Vec<u8>)> {
    if path.is_empty() {
        return None;
    }
    let path = wide(path);
    // SAFETY: every handle is released again; `pixels` holds side × side 32 bit pixels as described by `info`.
    unsafe {
        let mut icon: HICON = null_mut();
        if SHDefExtractIconW(path.as_ptr(), 0, 0, &mut icon, null_mut(), 256) != 0 || icon.is_null() {
            return None;
        }
        let mut parts: ICONINFO = std::mem::zeroed();
        let got = GetIconInfo(icon, &mut parts) != 0;
        DestroyIcon(icon);
        if !got {
            return None;
        }
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        let screen = GetDC(null_mut());
        GetDIBits(screen, parts.hbmColor, 0, 0, null_mut(), &mut info, DIB_RGB_COLORS);
        let side = info.bmiHeader.biWidth;
        let mut pixels = Vec::new();
        if (1..=256).contains(&side) && info.bmiHeader.biHeight == side {
            // Negative height: first row on top.
            info.bmiHeader.biHeight = -side;
            (info.bmiHeader.biPlanes, info.bmiHeader.biBitCount, info.bmiHeader.biCompression) = (1, 32, BI_RGB);
            pixels = vec![0u8; side as usize * side as usize * 4];
            let out = pixels.as_mut_ptr().cast();
            if GetDIBits(screen, parts.hbmColor, 0, side as u32, out, &mut info, DIB_RGB_COLORS) == 0 {
                pixels.clear();
            }
        }
        ReleaseDC(null_mut(), screen);
        DeleteObject(parts.hbmColor);
        DeleteObject(parts.hbmMask);
        if pixels.is_empty() {
            return None;
        }
        let opaque_missing = pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 0);
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
            if opaque_missing {
                pixel[3] = 255;
            }
        }
        Some((side as usize, pixels))
    }
}

/// Windows' own dialog for choosing a picture; blocks until it is closed.
pub fn pick_program() -> Option<String> {
    pick_file(t("Programm"), "*.exe")
}

/// The Explorer-style folder dialog, opened at `start`.
pub fn pick_folder(start: &std::path::Path) -> Option<std::path::PathBuf> {
    rfd::FileDialog::new().set_directory(start).pick_folder()
}

pub fn pick_backup() -> Option<String> {
    pick_file(t("Sicherung"), "backup-*.dat;*.dat")
}

pub fn pick_picture() -> Option<String> {
    pick_file(t("Bilder"), "*.png;*.jpg;*.jpeg;*.webp")
}

pub fn pick_gif() -> Option<String> {
    pick_file("GIF", "*.gif")
}

fn pick_file(label: &str, pattern: &str) -> Option<String> {
    let filter: Vec<u16> = format!("{label}\0{pattern}\0\0").encode_utf16().collect();
    let mut file = [0u16; 1024];
    // SAFETY: the buffers outlive the call and their lengths are passed along.
    let chosen = unsafe {
        let mut dialog: OPENFILENAMEW = std::mem::zeroed();
        dialog.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        dialog.lpstrFilter = filter.as_ptr();
        dialog.lpstrFile = file.as_mut_ptr();
        dialog.nMaxFile = file.len() as u32;
        dialog.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
        GetOpenFileNameW(&mut dialog) != 0
    };
    chosen.then(|| narrow(&file))
}

/// Language of Windows' own menus and dialogs, as its numeric id.
pub fn ui_language() -> u16 {
    // SAFETY: takes no arguments and only reads a setting.
    unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() }
}

/// A few words over the running game, gone after two seconds. The window takes neither focus nor
/// clicks, and no recording sees it.
pub fn flash(text: &str) {
    let text = wide(text);
    std::thread::spawn(move || show_notice(&text));
}

const NOTICE_CLASS: &[u16] = &[b'C' as u16, b'C' as u16, b'N' as u16, 0];

fn show_notice(text: &[u16]) {
    use windows_sys::Win32::Graphics::Gdi as gdi;
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    // SAFETY: the class name and the text end in zero and outlive the calls; every handle made here
    // is released here.
    unsafe {
        let class = wm::WNDCLASSW {
            lpfnWndProc: Some(notice_events),
            lpszClassName: NOTICE_CLASS.as_ptr(),
            ..std::mem::zeroed()
        };
        // Fails from the second time on, which is fine.
        wm::RegisterClassW(&class);
        let screen = gdi::GetDC(std::ptr::null_mut());
        let dpi = gdi::GetDeviceCaps(screen, gdi::LOGPIXELSX as i32).max(96);
        let font = notice_font(dpi);
        let old = gdi::SelectObject(screen, font);
        let mut size: RECT = std::mem::zeroed();
        gdi::DrawTextW(screen, text.as_ptr(), -1, &mut size, gdi::DT_CALCRECT | gdi::DT_SINGLELINE);
        gdi::SelectObject(screen, old);
        gdi::DeleteObject(font);
        gdi::ReleaseDC(std::ptr::null_mut(), screen);
        let (width, height) = (size.right + 48 * dpi / 96, 44 * dpi / 96);

        let monitor = gdi::MonitorFromWindow(wm::GetForegroundWindow(), gdi::MONITOR_DEFAULTTONEAREST);
        let mut info: gdi::MONITORINFO = std::mem::zeroed();
        info.cbSize = size_of::<gdi::MONITORINFO>() as u32;
        gdi::GetMonitorInfoW(monitor, &mut info);
        let area = info.rcMonitor;
        let window = wm::CreateWindowExW(
            wm::WS_EX_TOPMOST | wm::WS_EX_LAYERED | wm::WS_EX_TRANSPARENT | wm::WS_EX_NOACTIVATE | wm::WS_EX_TOOLWINDOW,
            NOTICE_CLASS.as_ptr(),
            text.as_ptr(),
            wm::WS_POPUP,
            (area.left + area.right - width) / 2,
            area.top + 40 * dpi / 96,
            width,
            height,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        );
        if window.is_null() {
            return;
        }
        wm::SetLayeredWindowAttributes(window, 0, 235, wm::LWA_ALPHA);
        wm::SetWindowDisplayAffinity(window, wm::WDA_EXCLUDEFROMCAPTURE);
        wm::ShowWindow(window, wm::SW_SHOWNOACTIVATE);
        wm::SetTimer(window, 1, 2000, None);
        let mut message: wm::MSG = std::mem::zeroed();
        while wm::GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
            wm::DispatchMessageW(&message);
        }
    }
}

unsafe extern "system" fn notice_events(window: HWND, message: u32, wparam: usize, lparam: LPARAM) -> isize {
    use windows_sys::Win32::Graphics::Gdi as gdi;
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    // SAFETY: Windows passes a live window; the buffer's length is passed with it.
    unsafe {
        match message {
            wm::WM_PAINT => {
                let mut paint: gdi::PAINTSTRUCT = std::mem::zeroed();
                let target = gdi::BeginPaint(window, &mut paint);
                let mut area: RECT = std::mem::zeroed();
                wm::GetClientRect(window, &mut area);
                let mut text = [0u16; 128];
                wm::GetWindowTextW(window, text.as_mut_ptr(), text.len() as i32);
                paint_notice(target, area, &text);
                gdi::EndPaint(window, &paint);
                0
            }
            wm::WM_TIMER => {
                wm::DestroyWindow(window);
                0
            }
            wm::WM_DESTROY => {
                wm::PostQuitMessage(0);
                0
            }
            _ => wm::DefWindowProcW(window, message, wparam, lparam),
        }
    }
}

fn notice_font(dpi: i32) -> windows_sys::Win32::Graphics::Gdi::HGDIOBJ {
    use windows_sys::Win32::Graphics::Gdi as gdi;
    let face = wide("Segoe UI");
    // SAFETY: the name ends in zero.
    unsafe { gdi::CreateFontW(-17 * dpi / 96, 0, 0, 0, 600, 0, 0, 0, 0, 0, 0, 5, 0, face.as_ptr()) }
}

/// Dark box with the program's orange edge. `text` ends in zero.
///
/// # Safety
/// `target` has to be a live device context.
unsafe fn paint_notice(target: windows_sys::Win32::Graphics::Gdi::HDC, area: RECT, text: &[u16]) {
    use windows_sys::Win32::Graphics::Gdi as gdi;
    // SAFETY: the caller gives a live context; brushes and font are released here.
    unsafe {
        let dpi = gdi::GetDeviceCaps(target, gdi::LOGPIXELSX as i32).max(96);
        let fill = |area: &RECT, colour: u32| {
            let brush = gdi::CreateSolidBrush(colour);
            gdi::FillRect(target, area, brush);
            gdi::DeleteObject(brush);
        };
        fill(&area, 0x0018_1818);
        fill(&RECT { right: area.left + 5 * dpi / 96, ..area }, 0x0035_6BFF);
        let font = notice_font(dpi);
        let old = gdi::SelectObject(target, font);
        gdi::SetBkMode(target, gdi::TRANSPARENT as _);
        gdi::SetTextColor(target, 0x00F0_F0F0);
        let mut inside = area;
        gdi::DrawTextW(target, text.as_ptr(), -1, &mut inside, gdi::DT_CENTER | gdi::DT_VCENTER | gdi::DT_SINGLELINE);
        gdi::SelectObject(target, old);
        gdi::DeleteObject(font);
    }
}

#[cfg(test)]
mod notice_tests {
    use super::*;
    use windows_sys::Win32::Graphics::Gdi as gdi;

    /// Drawn into memory, so nothing appears on the screen.
    #[test]
    fn the_notice_shows_its_edge_and_words() {
        // SAFETY: everything made here is released here.
        unsafe {
            let screen = gdi::GetDC(std::ptr::null_mut());
            let memory = gdi::CreateCompatibleDC(screen);
            let bitmap = gdi::CreateCompatibleBitmap(screen, 300, 60);
            let old = gdi::SelectObject(memory, bitmap);
            paint_notice(memory, RECT { left: 0, top: 0, right: 300, bottom: 60 }, &wide("Clip saved"));
            assert_eq!(gdi::GetPixel(memory, 1, 30), 0x0035_6BFF);
            assert_eq!(gdi::GetPixel(memory, 250, 5), 0x0018_1818);
            assert!((60..240).any(|x| (15..45).any(|y| gdi::GetPixel(memory, x, y) == 0x00F0_F0F0)));
            gdi::SelectObject(memory, old);
            gdi::DeleteObject(bitmap);
            gdi::DeleteDC(memory);
            gdi::ReleaseDC(std::ptr::null_mut(), screen);
        }
    }
}
