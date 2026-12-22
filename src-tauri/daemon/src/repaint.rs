use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows_sys::Win32::System::Console::*;
pub fn repaint(pid: u32) -> bool {
    if pid == 0 { return false; }
    let Ok(exe) = std::env::current_exe() else { return false; };
    use std::os::windows::process::CommandExt;
    let Ok(mut child) = Command::new(exe).arg("--repaint-console").arg(pid.to_string()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(0x0800_0000).spawn() else { return false; };
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if let Ok(Some(s)) = child.try_wait() { return s.success(); }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = child.kill(); let _ = child.wait(); false
}
pub fn run(pid: u32) -> u8 {
    unsafe { FreeConsole(); if AttachConsole(pid) == 0 { return 1; } }
    let name: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
    let h = unsafe { CreateFileW(name.as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut()) };
    let code = if h == INVALID_HANDLE_VALUE || h.is_null() { 2 } else { let c = paint(h); unsafe { CloseHandle(h) }; c };
    unsafe { FreeConsole() };
    code
}
fn paint(h: HANDLE) -> u8 {
    let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    if unsafe { GetConsoleScreenBufferInfo(h, &mut info) } == 0 { return 3; }
    let (w, ht) = (info.srWindow.Right - info.srWindow.Left + 1, info.srWindow.Bottom - info.srWindow.Top + 1);
    if w <= 0 || ht <= 0 || (w as usize).checked_mul(ht as usize).map_or(true, |n| n > 4 * 1024 * 1024) { return 4; }
    let mut cells = vec![CHAR_INFO::default(); w as usize * ht as usize];
    let (size, origin, mut rect) = (COORD { X: w, Y: ht }, COORD { X: 0, Y: 0 }, info.srWindow);
    if unsafe { ReadConsoleOutputW(h, cells.as_mut_ptr(), size, origin, &mut rect) } == 0 { return 5; }
    rect = info.srWindow;
    if unsafe { WriteConsoleOutputW(h, cells.as_ptr(), size, origin, &mut rect) } == 0 { return 6; }
    let mut latest: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    let sync = if unsafe { GetConsoleScreenBufferInfo(h, &mut latest) } != 0 { latest } else { info };
    unsafe { SetConsoleCursorPosition(h, sync.dwCursorPosition); SetConsoleTextAttribute(h, sync.wAttributes); let mut cur: CONSOLE_CURSOR_INFO = std::mem::zeroed(); if GetConsoleCursorInfo(h, &mut cur) != 0 { SetConsoleCursorInfo(h, &cur); } }
    0
}
