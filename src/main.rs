#![windows_subsystem = "windows"]

use std::cell::RefCell;
use std::ffi::c_void;
use std::fs;
use std::mem::{size_of, zeroed};
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, FILETIME, GetLastError, HMODULE, HWND, LPARAM, LRESULT,
    POINT, RECT, SIZE, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
    BLENDFUNCTION, BeginPaint, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection,
    CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_LEFT, DT_RIGHT,
    DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint, EnumDisplayMonitors,
    FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, GdiFlush, GetDC, GetMonitorInfoW, HBITMAP, HDC, HFONT,
    HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST, MonitorFromWindow, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, ReleaseDC, ScreenToClient, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleW, GetProcAddress, LoadLibraryW,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{CreateMutexW, GetSystemTimes};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, FindWindowExW, FindWindowW, GW_HWNDPREV, GWL_EXSTYLE, GetClientRect,
    GetCursorPos, GetMessageW, GetWindow, GetWindowLongW, GetWindowRect, HWND_TOP, IDC_ARROW,
    IsWindow, IsWindowVisible, LoadCursorW, MA_NOACTIVATE, MF_CHECKED, MF_POPUP, MF_SEPARATOR,
    MF_STRING, MF_UNCHECKED, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetForegroundWindow, SetTimer,
    SetWindowPos, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, TrackPopupMenu,
    TranslateMessage, ULW_ALPHA, UpdateLayeredWindow, WM_CAPTURECHANGED, WM_COMMAND, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_NULL, WM_PAINT, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_CHILD,
    WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_LAYOUTRTL, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

const COL_WIDTH: i32 = 66;
const PAD_X: i32 = 8;
const COL_GAP: i32 = 10;
const ROW_HEIGHT: i32 = 16;
const DEFAULT_BAR_HEIGHT: i32 = 48;
const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_ID: usize = 1;
const TIMER_MS: u32 = 1000;

const CMD_CPU: usize = 1001;
const CMD_RAM: usize = 1002;
const CMD_GPU: usize = 1003;
const CMD_MOVE_LEFT: usize = 1010;
const CMD_MOVE_RIGHT: usize = 1011;
const CMD_RESET_POS: usize = 1012;
const CMD_MON_ALL: usize = 1020;
const CMD_MON_BASE: usize = 1021; // 1021..1036 for individual monitors
const CMD_STARTUP: usize = 1050;
const CMD_EXIT: usize = 1099;

const MONITORINFOF_PRIMARY: u32 = 1;

#[repr(C)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

type NvmlInitFn = unsafe extern "C" fn() -> i32;
type NvmlShutdownFn = unsafe extern "C" fn() -> i32;
type NvmlGetHandleFn = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
type NvmlGetUtilFn = unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> i32;

struct HardwareReader {
    prev_idle: u64,
    prev_kernel: u64,
    prev_user: u64,
    has_prev_cpu: bool,
    nvml_device: *mut c_void,
    nvml_util_fn: Option<NvmlGetUtilFn>,
    nvml_shutdown_fn: Option<NvmlShutdownFn>,
}

impl HardwareReader {
    fn new() -> Self {
        let mut r = Self {
            prev_idle: 0,
            prev_kernel: 0,
            prev_user: 0,
            has_prev_cpu: false,
            nvml_device: null_mut(),
            nvml_util_fn: None,
            nvml_shutdown_fn: None,
        };
        let _ = r.read_cpu_percent();
        r.init_nvml();
        r
    }

    fn init_nvml(&mut self) {
        unsafe {
            let dll = to_wide("nvml.dll");
            let hmod = LoadLibraryW(dll.as_ptr());
            if hmod.is_null() {
                return;
            }
            let p_init = GetProcAddress(hmod, b"nvmlInit_v2\0".as_ptr());
            let p_handle = GetProcAddress(hmod, b"nvmlDeviceGetHandleByIndex_v2\0".as_ptr());
            let p_util = GetProcAddress(hmod, b"nvmlDeviceGetUtilizationRates\0".as_ptr());
            let p_shut = GetProcAddress(hmod, b"nvmlShutdown\0".as_ptr());

            if let (Some(f_init), Some(f_handle), Some(f_util)) = (p_init, p_handle, p_util) {
                let init_fn: NvmlInitFn = std::mem::transmute(f_init);
                let handle_fn: NvmlGetHandleFn = std::mem::transmute(f_handle);
                let util_fn: NvmlGetUtilFn = std::mem::transmute(f_util);
                if init_fn() == 0 {
                    let mut dev: *mut c_void = null_mut();
                    if handle_fn(0, &mut dev) == 0 && !dev.is_null() {
                        self.nvml_device = dev;
                        self.nvml_util_fn = Some(util_fn);
                        if let Some(f_shut) = p_shut {
                            self.nvml_shutdown_fn = Some(std::mem::transmute(f_shut));
                        }
                    }
                }
            }
        }
    }

    fn read_cpu_percent(&mut self) -> i32 {
        unsafe {
            let mut idle: FILETIME = zeroed();
            let mut kernel: FILETIME = zeroed();
            let mut user: FILETIME = zeroed();
            if GetSystemTimes(&mut idle, &mut kernel, &mut user) == 0 {
                return 0;
            }
            let idle_u = ft_to_u64(idle);
            let kernel_u = ft_to_u64(kernel);
            let user_u = ft_to_u64(user);

            let pct = if self.has_prev_cpu {
                let d_idle = idle_u.saturating_sub(self.prev_idle);
                let d_kernel = kernel_u.saturating_sub(self.prev_kernel);
                let d_user = user_u.saturating_sub(self.prev_user);
                let total = d_kernel.saturating_add(d_user);
                if total > 0 {
                    let busy = total.saturating_sub(d_idle);
                    ((busy as f64 / total as f64) * 100.0).round() as i32
                } else {
                    0
                }
            } else {
                0
            };

            self.prev_idle = idle_u;
            self.prev_kernel = kernel_u;
            self.prev_user = user_u;
            self.has_prev_cpu = true;
            pct.clamp(0, 100)
        }
    }

    fn read_ram_percent(&self) -> i32 {
        unsafe {
            let mut mem: MEMORYSTATUSEX = zeroed();
            mem.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&mut mem) != 0 {
                (mem.dwMemoryLoad as i32).clamp(0, 100)
            } else {
                0
            }
        }
    }

    fn read_gpu_percent(&self) -> i32 {
        if let Some(util_fn) = self.nvml_util_fn {
            if !self.nvml_device.is_null() {
                unsafe {
                    let mut util = NvmlUtilization { gpu: 0, memory: 0 };
                    if util_fn(self.nvml_device, &mut util) == 0 {
                        return (util.gpu as i32).clamp(0, 100);
                    }
                }
            }
        }
        -1
    }
}

impl Drop for HardwareReader {
    fn drop(&mut self) {
        if let Some(shut) = self.nvml_shutdown_fn {
            unsafe {
                let _ = shut();
            }
        }
    }
}

#[derive(Clone)]
struct Settings {
    show_cpu: bool,
    show_ram: bool,
    show_gpu: bool,
    all_monitors: bool,
    selected_monitors: Vec<usize>, // 0-based monitor indices when all_monitors == false
    monitor_positions: Vec<(usize, bool, i32)>, // (monitor_index, auto_dock, offset_from_right)
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            show_cpu: true,
            show_ram: true,
            show_gpu: true,
            all_monitors: false,
            selected_monitors: vec![0],
            monitor_positions: Vec::new(),
        }
    }
}

impl Settings {
    fn get_pos(&self, mon_idx: usize) -> (bool, i32) {
        self.monitor_positions
            .iter()
            .find(|p| p.0 == mon_idx)
            .map(|p| (p.1, p.2))
            .unwrap_or((true, 160))
    }

    fn set_pos(&mut self, mon_idx: usize, auto_dock: bool, offset: i32) {
        if let Some(p) = self.monitor_positions.iter_mut().find(|p| p.0 == mon_idx) {
            p.1 = auto_dock;
            p.2 = offset;
        } else {
            self.monitor_positions.push((mon_idx, auto_dock, offset));
        }
    }

    fn path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("TraySysMonitor").join("settings.ini"))
    }

    fn load() -> Self {
        let mut s = Self::default();
        let Some(p) = Self::path() else { return s };
        let Ok(content) = fs::read_to_string(p) else { return s };
        for line in content.lines() {
            let line = line.trim();
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim();
                let v = v.trim();
                match k {
                    "ShowCpu" => s.show_cpu = v.eq_ignore_ascii_case("true"),
                    "ShowRam" => s.show_ram = v.eq_ignore_ascii_case("true"),
                    "ShowGpu" => s.show_gpu = v.eq_ignore_ascii_case("true"),
                    "AllMonitors" => s.all_monitors = v.eq_ignore_ascii_case("true"),
                    "MonitorPositions" => {
                        for item in v.split(';') {
                            let parts: Vec<&str> = item.split(':').collect();
                            if parts.len() == 3 {
                                if let (Ok(idx), Ok(ad), Ok(off)) = (
                                    parts[0].trim().parse::<usize>(),
                                    parts[1].trim().parse::<u8>(),
                                    parts[2].trim().parse::<i32>(),
                                ) {
                                    s.set_pos(idx, ad != 0, off);
                                }
                            }
                        }
                    }
                    "SelectedMonitors" => {
                        let list: Vec<usize> = v
                            .split(',')
                            .filter_map(|x| x.trim().parse::<usize>().ok())
                            .collect();
                        if !list.is_empty() {
                            s.selected_monitors = list;
                        }
                    }
                    _ => {}
                }
            }
        }
        if !s.show_cpu && !s.show_ram && !s.show_gpu {
            s.show_cpu = true;
        }
        if s.selected_monitors.is_empty() {
            s.selected_monitors.push(0);
        }
        s
    }

    fn save(&self) {
        let Some(p) = Self::path() else { return };
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mons: Vec<String> = self.selected_monitors.iter().map(|i| i.to_string()).collect();
        let pos_str: Vec<String> = self
            .monitor_positions
            .iter()
            .map(|(idx, ad, off)| format!("{}:{}:{}", idx, if *ad { 1 } else { 0 }, off))
            .collect();
        let content = format!(
            "ShowCpu={}\r\nShowRam={}\r\nShowGpu={}\r\nAllMonitors={}\r\nMonitorPositions={}\r\nSelectedMonitors={}\r\n",
            self.show_cpu,
            self.show_ram,
            self.show_gpu,
            self.all_monitors,
            pos_str.join(";"),
            mons.join(",")
        );
        let _ = fs::write(p, content);
    }
}

#[derive(Clone)]
struct MonitorTarget {
    index: usize,
    is_primary: bool,
    hmonitor: HMONITOR,
    mon_rect: RECT,
    taskbar_hwnd: HWND,
    tb_rect: RECT,
}

struct BarWindow {
    hwnd: HWND,
    monitor_index: usize,
    taskbar_hwnd: HWND,
    last_x: i32,
    last_y: i32,
    last_w: i32,
    last_h: i32,
    hovered: bool,
}

struct AppState {
    settings: Settings,
    reader: HardwareReader,
    cpu_pct: i32,
    ram_pct: i32,
    gpu_pct: i32,
    bars: Vec<BarWindow>,
    monitors: Vec<MonitorTarget>,
    h_inst: HMODULE,
    ctrl_hwnd: HWND,
    taskbar_created_msg: u32,
    menu_monitor_index: usize,
    status_logged: bool,
    light_taskbar: bool,
    label_font: HFONT,
    value_font: HFONT,
    dragging: bool,
    drag_hwnd: HWND,
    drag_start_x: i32,
    drag_start_offset: i32,
}

thread_local! {
    static APP: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn ft_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn is_light_taskbar() -> bool {
    unsafe {
        let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        let name = to_wide("SystemUsesLightTheme");
        let mut hkey: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let mut val: u32 = 0;
        let mut sz: u32 = size_of::<u32>() as u32;
        let res = RegQueryValueExW(
            hkey,
            name.as_ptr(),
            null(),
            null_mut(),
            &mut val as *mut u32 as *mut u8,
            &mut sz,
        );
        RegCloseKey(hkey);
        res == 0 && val == 1
    }
}

fn bar_width(s: &Settings) -> i32 {
    let mut count = 0;
    if s.show_cpu {
        count += 1;
    }
    if s.show_ram {
        count += 1;
    }
    if s.show_gpu {
        count += 1;
    }
    if count < 1 {
        count = 1;
    }
    let cols = if count <= 2 { 1 } else { 2 };
    PAD_X * 2 + cols * COL_WIDTH + (cols - 1) * COL_GAP
}

unsafe extern "system" fn enum_mon_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _lprect: *mut RECT,
    lparam: LPARAM,
) -> i32 {
    let list = &mut *(lparam as *mut Vec<(HMONITOR, RECT, bool)>);
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(hmon, &mut mi) != 0 {
        let is_primary = (mi.dwFlags & MONITORINFOF_PRIMARY) != 0;
        list.push((hmon, mi.rcMonitor, is_primary));
    }
    1
}

fn discover_monitors() -> Vec<MonitorTarget> {
    unsafe {
        let mut raw_mons: Vec<(HMONITOR, RECT, bool)> = Vec::new();
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(enum_mon_proc),
            &mut raw_mons as *mut _ as LPARAM,
        );
        // Primary first, then left-to-right
        raw_mons.sort_by(|a, b| b.2.cmp(&a.2).then(a.1.left.cmp(&b.1.left)));

        let mut taskbars: Vec<(HWND, HMONITOR, RECT)> = Vec::new();
        let primary_cls = to_wide("Shell_TrayWnd");
        let tb_main = FindWindowW(primary_cls.as_ptr(), null());
        if !tb_main.is_null() {
            let mut r: RECT = zeroed();
            if GetWindowRect(tb_main, &mut r) != 0 {
                let hm = MonitorFromWindow(tb_main, MONITOR_DEFAULTTONEAREST);
                taskbars.push((tb_main, hm, r));
            }
        }

        let sec_cls = to_wide("Shell_SecondaryTrayWnd");
        let mut prev: HWND = null_mut();
        loop {
            let sec = FindWindowExW(null_mut(), prev, sec_cls.as_ptr(), null());
            if sec.is_null() {
                break;
            }
            let mut r: RECT = zeroed();
            if GetWindowRect(sec, &mut r) != 0 {
                let hm = MonitorFromWindow(sec, MONITOR_DEFAULTTONEAREST);
                taskbars.push((sec, hm, r));
            }
            prev = sec;
        }

        let mut targets = Vec::new();
        for (idx, (hmon, mon_rect, is_primary)) in raw_mons.into_iter().enumerate() {
            if let Some((tb_hwnd, _, tb_rect)) = taskbars.iter().find(|t| t.1 == hmon) {
                targets.push(MonitorTarget {
                    index: idx,
                    is_primary,
                    hmonitor: hmon,
                    mon_rect,
                    taskbar_hwnd: *tb_hwnd,
                    tb_rect: *tb_rect,
                });
            }
        }
        targets
    }
}

fn default_offset_for_taskbar(mon: &MonitorTarget) -> i32 {
    unsafe {
        if mon.is_primary {
            let notify_cls = to_wide("TrayNotifyWnd");
            let notify = FindWindowExW(mon.taskbar_hwnd, null_mut(), notify_cls.as_ptr(), null());
            if !notify.is_null() {
                let mut nr: RECT = zeroed();
                if GetWindowRect(notify, &mut nr) != 0 && nr.left > mon.tb_rect.left {
                    return (mon.tb_rect.right - nr.left).max(16) + 8;
                }
            }
        }
        110
    }
}

fn is_startup_enabled() -> bool {
    unsafe {
        let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
        let name = to_wide("TraySysMonitor");
        let mut hkey: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let res = RegQueryValueExW(hkey, name.as_ptr(), null(), null_mut(), null_mut(), null_mut());
        RegCloseKey(hkey);
        res == 0
    }
}

fn toggle_startup() {
    unsafe {
        let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
        let name = to_wide("TraySysMonitor");
        let mut hkey: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_WRITE, &mut hkey) != 0 {
            return;
        }
        if is_startup_enabled() {
            RegDeleteValueW(hkey, name.as_ptr());
        } else {
            let mut buf = vec![0u16; 1024];
            let len = GetModuleFileNameW(null_mut(), buf.as_mut_ptr(), buf.len() as u32) as usize;
            if len > 0 {
                let exe = String::from_utf16_lossy(&buf[..len]);
                let quoted = to_wide(&format!("\"{}\"", exe));
                RegSetValueExW(
                    hkey,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    quoted.as_ptr() as *const u8,
                    (quoted.len() * 2) as u32,
                );
            }
        }
        RegCloseKey(hkey);
    }
}

fn compute_client_pos(mon: &MonitorTarget, settings: &Settings, w: i32) -> (i32, i32, i32) {
    let (auto_dock, saved_offset) = settings.get_pos(mon.index);
    let offset = if auto_dock {
        default_offset_for_taskbar(mon)
    } else {
        saved_offset
    };

    let min_x = mon.tb_rect.left + 8;
    let max_x = (mon.tb_rect.right - w - 8).max(min_x);
    let x_screen = (mon.tb_rect.right - w - offset).clamp(min_x, max_x);

    unsafe {
        let mut tb_client: RECT = zeroed();
        GetClientRect(mon.taskbar_hwnd, &mut tb_client);
        let tb_h = (tb_client.bottom - tb_client.top).clamp(32, 80);
        let is_rtl = (GetWindowLongW(mon.taskbar_hwnd, GWL_EXSTYLE) & WS_EX_LAYOUTRTL as i32) != 0;
        let mut pt = POINT {
            x: if is_rtl { x_screen + w } else { x_screen },
            y: mon.tb_rect.top,
        };
        ScreenToClient(mon.taskbar_hwnd, &mut pt);
        (pt.x, 0, tb_h)
    }
}

fn write_status_log(lines: &[String]) {
    if let Some(p) = Settings::path().and_then(|s| s.parent().map(|d| d.join("status.log"))) {
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(p, lines.join("\r\n") + "\r\n");
    }
}

fn sync_bars_and_layout(state: &mut AppState) {
    state.monitors = discover_monitors();
    let w = bar_width(&state.settings);

    let desired_indices: Vec<usize> = state
        .monitors
        .iter()
        .filter(|m| {
            state.settings.all_monitors || state.settings.selected_monitors.contains(&m.index)
        })
        .map(|m| m.index)
        .collect();

    // Remove bars that are no longer desired, invalid, or whose taskbar HWND changed (e.g. Explorer restart)
    state.bars.retain(|b| {
        let valid_target = desired_indices.contains(&b.monitor_index)
            && state
                .monitors
                .iter()
                .find(|m| m.index == b.monitor_index)
                .map(|m| m.taskbar_hwnd == b.taskbar_hwnd)
                .unwrap_or(false);
        let windows_alive = unsafe { IsWindow(b.hwnd) != 0 && IsWindow(b.taskbar_hwnd) != 0 };
        if valid_target && windows_alive {
            true
        } else {
            unsafe {
                if IsWindow(b.hwnd) != 0 {
                    DestroyWindow(b.hwnd);
                }
            }
            state.status_logged = false;
            false
        }
    });

    let mut log_lines: Vec<String> = Vec::new();
    let mut should_log = !state.status_logged;

    // Create missing bars natively as WS_CHILD | WS_EX_LAYERED inside the taskbar
    let cls_name = to_wide("TraySysMonitorBarClass");
    for &idx in &desired_indices {
        if !state.bars.iter().any(|b| b.monitor_index == idx) {
            if let Some(mon) = state.monitors.iter().find(|m| m.index == idx) {
                unsafe {
                    let hwnd = CreateWindowExW(
                        WS_EX_LAYERED | WS_EX_NOACTIVATE,
                        cls_name.as_ptr(),
                        null(),
                        WS_CHILD | WS_CLIPSIBLINGS,
                        0,
                        0,
                        w,
                        DEFAULT_BAR_HEIGHT,
                        mon.taskbar_hwnd,
                        null_mut(),
                        state.h_inst,
                        null(),
                    );
                    let err = if hwnd.is_null() { GetLastError() } else { 0 };
                    should_log = true;
                    log_lines.push(format!(
                        "create mon={} tb=0x{:X} hwnd=0x{:X} err={}",
                        idx,
                        mon.taskbar_hwnd as usize,
                        hwnd as usize,
                        err
                    ));
                    if !hwnd.is_null() {
                        state.bars.push(BarWindow {
                            hwnd,
                            monitor_index: idx,
                            taskbar_hwnd: mon.taskbar_hwnd,
                            last_x: i32::MIN,
                            last_y: i32::MIN,
                            last_w: 0,
                            last_h: 0,
                            hovered: false,
                        });
                    }
                }
            }
        }
    }

    // Render layered surface and maintain top sibling Z-order inside each parent taskbar
    for bar in &mut state.bars {
        if let Some(mon) = state.monitors.iter().find(|m| m.index == bar.monitor_index) {
            let (client_x, client_y, tb_h) = compute_client_pos(mon, &state.settings, w);

            let (ulw_ok, ulw_err) = render_layered_bar(
                bar.hwnd,
                w,
                tb_h,
                bar.hovered,
                state.light_taskbar,
                &state.settings,
                state.cpu_pct,
                state.ram_pct,
                state.gpu_pct,
                state.label_font,
                state.value_font,
            );

            unsafe {
                let covered = !GetWindow(bar.hwnd, GW_HWNDPREV).is_null();
                let hidden = IsWindowVisible(bar.hwnd) == 0;
                let mut swp_ok = 1;
                let mut swp_err = 0;
                if covered
                    || hidden
                    || bar.last_x != client_x
                    || bar.last_y != client_y
                    || bar.last_w != w
                    || bar.last_h != tb_h
                {
                    swp_ok = SetWindowPos(
                        bar.hwnd,
                        HWND_TOP,
                        client_x,
                        client_y,
                        w,
                        tb_h,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                    if swp_ok == 0 {
                        swp_err = GetLastError();
                    }
                    bar.last_x = client_x;
                    bar.last_y = client_y;
                    bar.last_w = w;
                    bar.last_h = tb_h;
                }
                if should_log || !ulw_ok || swp_ok == 0 {
                    log_lines.push(format!(
                        "sync mon={} hwnd=0x{:X} pos=({},{}) size={}x{} ulw_ok={} ulw_err={} swp_ok={} swp_err={} vis={}",
                        bar.monitor_index,
                        bar.hwnd as usize,
                        client_x,
                        client_y,
                        w,
                        tb_h,
                        ulw_ok,
                        ulw_err,
                        swp_ok != 0,
                        swp_err,
                        IsWindowVisible(bar.hwnd) != 0
                    ));
                }
            }
        }
    }

    if should_log || !log_lines.is_empty() {
        let mut header = vec![format!(
            "monitors_found={} desired={:?} bars_count={}",
            state.monitors.len(),
            desired_indices,
            state.bars.len()
        )];
        header.extend(log_lines);
        write_status_log(&header);
        state.status_logged = true;
    }
}

#[inline]
fn blend_pixel(dst: &mut u32, r: u32, g: u32, b: u32, a: u32) {
    if a == 0 {
        return;
    }
    let sr = (r * a + 127) / 255;
    let sg = (g * a + 127) / 255;
    let sb = (b * a + 127) / 255;
    let d = *dst;
    let da = (d >> 24) & 0xFF;
    let dr = (d >> 16) & 0xFF;
    let dg = (d >> 8) & 0xFF;
    let db = d & 0xFF;
    let inv = 255 - a;
    let oa = (a + (da * inv + 127) / 255).min(255);
    let or = (sr + (dr * inv + 127) / 255).min(255);
    let og = (sg + (dg * inv + 127) / 255).min(255);
    let ob = (sb + (db * inv + 127) / 255).min(255);
    *dst = (oa << 24) | (or << 16) | (og << 8) | ob;
}

fn value_rgb(pct: i32, light: bool) -> (u32, u32, u32) {
    if pct < 0 {
        return (144, 144, 150);
    }
    if pct >= 90 {
        if light {
            (205, 45, 45)
        } else {
            (248, 113, 113)
        }
    } else if pct >= 75 {
        if light {
            (180, 110, 0)
        } else {
            (250, 204, 21)
        }
    } else if light {
        (24, 24, 27)
    } else {
        (245, 245, 245)
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_text_to_canvas(
    mem_dc: HDC,
    mask: &mut [u32],
    w: i32,
    h: i32,
    canvas: &mut [u32],
    font: HFONT,
    mut rect: RECT,
    text: &str,
    align_flags: u32,
    rgb: (u32, u32, u32),
) {
    mask.fill(0);
    let old_font = SelectObject(mem_dc, font as _);
    SetBkMode(mem_dc, TRANSPARENT as i32);
    SetTextColor(mem_dc, 0x00FFFFFF);
    let mut w_txt = to_wide(text);
    DrawTextW(
        mem_dc,
        w_txt.as_mut_ptr(),
        (w_txt.len() - 1) as i32,
        &mut rect,
        align_flags | DT_VCENTER | DT_SINGLELINE,
    );
    SelectObject(mem_dc, old_font);
    GdiFlush();

    let y0 = rect.top.max(0);
    let y1 = rect.bottom.min(h);
    let x0 = rect.left.max(0);
    let x1 = rect.right.min(w);
    for py in y0..y1 {
        let row = (py * w) as usize;
        for px in x0..x1 {
            let idx = row + px as usize;
            let cov = mask[idx] & 0xFF;
            if cov > 0 {
                blend_pixel(&mut canvas[idx], rgb.0, rgb.1, rgb.2, cov);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_layered_bar(
    hwnd: HWND,
    w: i32,
    h: i32,
    hovered: bool,
    light_taskbar: bool,
    settings: &Settings,
    cpu_pct: i32,
    ram_pct: i32,
    gpu_pct: i32,
    label_font: HFONT,
    value_font: HFONT,
) -> (bool, u32) {
    if w <= 0 || h <= 0 {
        return (false, 0);
    }
    unsafe {
        let screen_dc = GetDC(null_mut());
        if screen_dc.is_null() {
            return (false, GetLastError());
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            let err = GetLastError();
            ReleaseDC(null_mut(), screen_dc);
            return (false, err);
        }

        let mut bi: BITMAPINFO = zeroed();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };

        let mut bits: *mut c_void = null_mut();
        let bmp: HBITMAP = CreateDIBSection(mem_dc, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bmp.is_null() || bits.is_null() {
            let err = GetLastError();
            if !bmp.is_null() {
                DeleteObject(bmp as _);
            }
            DeleteDC(mem_dc);
            ReleaseDC(null_mut(), screen_dc);
            return (false, err);
        }

        let old_bmp = SelectObject(mem_dc, bmp as _);
        let pixel_count = (w * h) as usize;
        let mut canvas = vec![0x0100_0000_u32; pixel_count];

        if hovered {
            let inset_x = 1.0_f32;
            let inset_y = 4.0_f32;
            let rad = 5.0_f32;
            let cx = w as f32 * 0.5;
            let cy = h as f32 * 0.5;
            let hx = cx - inset_x - 0.5;
            let hy = cy - inset_y - 0.5;
            let (hr, hg, hb, max_a) = if light_taskbar {
                (0_u32, 0_u32, 0_u32, 18.0_f32)
            } else {
                (255_u32, 255_u32, 255_u32, 24.0_f32)
            };

            for py in 0..h {
                let dy = (py as f32 + 0.5 - cy).abs() - (hy - rad);
                let row = (py * w) as usize;
                for px in 0..w {
                    let dx = (px as f32 + 0.5 - cx).abs() - (hx - rad);
                    let dist = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - rad;
                    if dist < 0.5 {
                        let cov = (0.5 - dist).clamp(0.0, 1.0);
                        let a = (max_a * cov).round() as u32;
                        blend_pixel(&mut canvas[row + px as usize], hr, hg, hb, a);
                    }
                }
            }
        }

        let mut metrics: Vec<(&str, String, (u32, u32, u32))> = Vec::with_capacity(3);
        if settings.show_cpu {
            metrics.push(("CPU", format!("{}%", cpu_pct), value_rgb(cpu_pct, light_taskbar)));
        }
        if settings.show_ram {
            metrics.push(("RAM", format!("{}%", ram_pct), value_rgb(ram_pct, light_taskbar)));
        }
        if settings.show_gpu {
            let txt = if gpu_pct >= 0 {
                format!("{}%", gpu_pct)
            } else {
                "N/A".to_string()
            };
            metrics.push(("GPU", txt, value_rgb(gpu_pct, light_taskbar)));
        }

        let lbl_rgb = if light_taskbar {
            (95_u32, 95_u32, 102_u32)
        } else {
            (168_u32, 168_u32, 176_u32)
        };
        let mask = std::slice::from_raw_parts_mut(bits as *mut u32, pixel_count);
        let stacked_top = (h - ROW_HEIGHT * 2) / 2;
        let single_top = (h - ROW_HEIGHT) / 2;

        for (i, (label, val, vrgb)) in metrics.iter().enumerate() {
            let (col_x, row_y) = match (metrics.len(), i) {
                (1, _) => (PAD_X, single_top),
                (2, 0) => (PAD_X, stacked_top),
                (2, _) => (PAD_X, stacked_top + ROW_HEIGHT),
                (_, 0) => (PAD_X, stacked_top),
                (_, 1) => (PAD_X, stacked_top + ROW_HEIGHT),
                _ => (PAD_X + COL_WIDTH + COL_GAP, single_top),
            };

            let r_lbl = RECT {
                left: col_x,
                top: row_y,
                right: col_x + 28,
                bottom: row_y + ROW_HEIGHT,
            };
            draw_text_to_canvas(
                mem_dc,
                mask,
                w,
                h,
                &mut canvas,
                label_font,
                r_lbl,
                label,
                DT_LEFT,
                lbl_rgb,
            );

            let r_val = RECT {
                left: col_x + 28,
                top: row_y,
                right: col_x + COL_WIDTH,
                bottom: row_y + ROW_HEIGHT,
            };
            draw_text_to_canvas(
                mem_dc,
                mask,
                w,
                h,
                &mut canvas,
                value_font,
                r_val,
                val,
                DT_RIGHT,
                *vrgb,
            );
        }

        mask.copy_from_slice(&canvas);

        let sz = SIZE { cx: w, cy: h };
        let src = POINT { x: 0, y: 0 };
        let bf = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let ok = UpdateLayeredWindow(
            hwnd,
            screen_dc,
            null(),
            &sz,
            mem_dc,
            &src,
            0,
            &bf,
            ULW_ALPHA,
        );
        let err = if ok == 0 { GetLastError() } else { 0 };

        SelectObject(mem_dc, old_bmp);
        DeleteObject(bmp as _);
        DeleteDC(mem_dc);
        ReleaseDC(null_mut(), screen_dc);
        (ok != 0, err)
    }
}

fn show_context_menu(bar_hwnd: HWND) {
    unsafe {
        let menu = CreatePopupMenu();
        let mon_menu = CreatePopupMenu();
        let mut owner_hwnd = bar_hwnd;

        APP.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let Some(state) = borrow.as_mut() else { return };

            state.menu_monitor_index = state
                .bars
                .iter()
                .find(|b| b.hwnd == bar_hwnd)
                .map(|b| b.monitor_index)
                .unwrap_or(0);
            if !state.ctrl_hwnd.is_null() {
                owner_hwnd = state.ctrl_hwnd;
            }

            let f_cpu = MF_STRING | if state.settings.show_cpu { MF_CHECKED } else { MF_UNCHECKED };
            let f_ram = MF_STRING | if state.settings.show_ram { MF_CHECKED } else { MF_UNCHECKED };
            let f_gpu = MF_STRING | if state.settings.show_gpu { MF_CHECKED } else { MF_UNCHECKED };

            AppendMenuW(menu, f_cpu, CMD_CPU, to_wide("CPU Usage").as_ptr());
            AppendMenuW(menu, f_ram, CMD_RAM, to_wide("RAM Usage").as_ptr());
            AppendMenuW(menu, f_gpu, CMD_GPU, to_wide("GPU Usage").as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, null());

            let f_all = MF_STRING
                | if state.settings.all_monitors {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
            AppendMenuW(mon_menu, f_all, CMD_MON_ALL, to_wide("All Monitors").as_ptr());
            AppendMenuW(mon_menu, MF_SEPARATOR, 0, null());

            for mon in &state.monitors {
                let checked = !state.settings.all_monitors
                    && state.settings.selected_monitors.contains(&mon.index);
                let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
                let title = if mon.is_primary {
                    format!("Monitor {} (Primary)", mon.index + 1)
                } else {
                    format!("Monitor {}", mon.index + 1)
                };
                AppendMenuW(mon_menu, flags, CMD_MON_BASE + mon.index, to_wide(&title).as_ptr());
            }

            AppendMenuW(menu, MF_POPUP, mon_menu as usize, to_wide("Monitors").as_ptr());
            AppendMenuW(
                menu,
                MF_STRING,
                CMD_MOVE_LEFT,
                to_wide("Move Left  (<- 20px)").as_ptr(),
            );
            AppendMenuW(
                menu,
                MF_STRING,
                CMD_MOVE_RIGHT,
                to_wide("Move Right (-> 20px)").as_ptr(),
            );
            AppendMenuW(
                menu,
                MF_STRING,
                CMD_RESET_POS,
                to_wide("Reset Position (Left of Clock)").as_ptr(),
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, null());

            let f_start = MF_STRING | if is_startup_enabled() { MF_CHECKED } else { MF_UNCHECKED };
            AppendMenuW(
                menu,
                f_start,
                CMD_STARTUP,
                to_wide("Run at Windows Startup").as_ptr(),
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(menu, MF_STRING, CMD_EXIT, to_wide("Exit").as_ptr());
        });

        let mut pt: POINT = zeroed();
        GetCursorPos(&mut pt);
        SetForegroundWindow(owner_hwnd);
        TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            owner_hwnd,
            null(),
        );
        PostMessageW(owner_hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
    }
}

fn handle_command(cmd: usize) {
    if cmd == CMD_EXIT {
        unsafe {
            PostQuitMessage(0);
        }
        return;
    }
    if cmd == CMD_STARTUP {
        toggle_startup();
        return;
    }

    APP.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(state) = borrow.as_mut() else { return };
        let mon_idx = state.menu_monitor_index;

        match cmd {
            CMD_CPU => {
                state.settings.show_cpu = !state.settings.show_cpu;
                if !state.settings.show_cpu && !state.settings.show_ram && !state.settings.show_gpu {
                    state.settings.show_cpu = true;
                }
            }
            CMD_RAM => {
                state.settings.show_ram = !state.settings.show_ram;
                if !state.settings.show_cpu && !state.settings.show_ram && !state.settings.show_gpu {
                    state.settings.show_ram = true;
                }
            }
            CMD_GPU => {
                state.settings.show_gpu = !state.settings.show_gpu;
                if !state.settings.show_cpu && !state.settings.show_ram && !state.settings.show_gpu {
                    state.settings.show_gpu = true;
                }
            }
            CMD_MOVE_LEFT => {
                let (auto_dock, mut offset) = state.settings.get_pos(mon_idx);
                if auto_dock {
                    if let Some(m) = state.monitors.iter().find(|m| m.index == mon_idx) {
                        offset = default_offset_for_taskbar(m);
                    }
                }
                state.settings.set_pos(mon_idx, false, offset + 20);
            }
            CMD_MOVE_RIGHT => {
                let (auto_dock, mut offset) = state.settings.get_pos(mon_idx);
                if auto_dock {
                    if let Some(m) = state.monitors.iter().find(|m| m.index == mon_idx) {
                        offset = default_offset_for_taskbar(m);
                    }
                }
                state.settings.set_pos(mon_idx, false, (offset - 20).max(8));
            }
            CMD_RESET_POS => {
                let (_, offset) = state.settings.get_pos(mon_idx);
                state.settings.set_pos(mon_idx, true, offset);
            }
            CMD_MON_ALL => {
                state.settings.all_monitors = true;
            }
            x if x >= CMD_MON_BASE && x < CMD_MON_BASE + 16 => {
                let idx = x - CMD_MON_BASE;
                if state.settings.all_monitors {
                    state.settings.all_monitors = false;
                    state.settings.selected_monitors = vec![idx];
                } else if state.settings.selected_monitors.contains(&idx) {
                    if state.settings.selected_monitors.len() > 1 {
                        state.settings.selected_monitors.retain(|&m| m != idx);
                    }
                } else {
                    state.settings.selected_monitors.push(idx);
                }
            }
            _ => return,
        }

        state.settings.save();
        sync_bars_and_layout(state);
    });
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            BeginPaint(hwnd, &mut ps);
            EndPaint(hwnd, &mut ps);
            0
        }
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_DISPLAYCHANGE => {
            APP.with(|cell| {
                if let Ok(mut borrow) = cell.try_borrow_mut() {
                    if let Some(state) = borrow.as_mut() {
                        if hwnd == state.ctrl_hwnd {
                            sync_bars_and_layout(state);
                        }
                    }
                }
            });
            0
        }
        WM_SETTINGCHANGE => {
            APP.with(|cell| {
                if let Ok(mut borrow) = cell.try_borrow_mut() {
                    if let Some(state) = borrow.as_mut() {
                        if hwnd == state.ctrl_hwnd {
                            state.light_taskbar = is_light_taskbar();
                            sync_bars_and_layout(state);
                        }
                    }
                }
            });
            0
        }
        WM_TIMER => {
            if wparam == TIMER_ID {
                APP.with(|cell| {
                    if let Some(state) = cell.borrow_mut().as_mut() {
                        state.cpu_pct = state.reader.read_cpu_percent();
                        state.ram_pct = state.reader.read_ram_percent();
                        state.gpu_pct = state.reader.read_gpu_percent();
                        sync_bars_and_layout(state);
                    }
                });
            }
            0
        }
        WM_LBUTTONDOWN => {
            let mut pt: POINT = zeroed();
            GetCursorPos(&mut pt);
            APP.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    let mon_idx = state
                        .bars
                        .iter()
                        .find(|b| b.hwnd == hwnd)
                        .map(|b| b.monitor_index)
                        .unwrap_or(0);
                    let (auto_dock, mut offset) = state.settings.get_pos(mon_idx);
                    if auto_dock {
                        if let Some(mon) = state.monitors.iter().find(|m| m.index == mon_idx) {
                            offset = default_offset_for_taskbar(mon);
                        }
                        state.settings.set_pos(mon_idx, false, offset);
                    }
                    state.dragging = true;
                    state.drag_hwnd = hwnd;
                    state.drag_start_x = pt.x;
                    state.drag_start_offset = offset;
                }
            });
            SetCapture(hwnd);
            0
        }
        WM_MOUSEMOVE => {
            let mut pt: POINT = zeroed();
            GetCursorPos(&mut pt);
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            TrackMouseEvent(&mut tme);
            APP.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    if state.dragging && state.drag_hwnd == hwnd {
                        let mon_idx = state
                            .bars
                            .iter()
                            .find(|b| b.hwnd == hwnd)
                            .map(|b| b.monitor_index)
                            .unwrap_or(0);
                        let dx = pt.x - state.drag_start_x;
                        let new_offset = (state.drag_start_offset - dx).max(8);
                        state.settings.set_pos(mon_idx, false, new_offset);
                        if let Some(mon) = state.monitors.iter().find(|m| m.index == mon_idx) {
                            let w = bar_width(&state.settings);
                            let (client_x, client_y, tb_h) =
                                compute_client_pos(mon, &state.settings, w);
                            if let Some(bar) = state.bars.iter_mut().find(|b| b.hwnd == hwnd) {
                                SetWindowPos(
                                    bar.hwnd,
                                    HWND_TOP,
                                    client_x,
                                    client_y,
                                    w,
                                    tb_h,
                                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                                );
                                bar.last_x = client_x;
                                bar.last_y = client_y;
                                bar.last_w = w;
                                bar.last_h = tb_h;
                            }
                        }
                    } else {
                        let settings = &state.settings;
                        let cpu_pct = state.cpu_pct;
                        let ram_pct = state.ram_pct;
                        let gpu_pct = state.gpu_pct;
                        let light_taskbar = state.light_taskbar;
                        let label_font = state.label_font;
                        let value_font = state.value_font;
                        if let Some(bar) = state.bars.iter_mut().find(|b| b.hwnd == hwnd) {
                            if !bar.hovered {
                                bar.hovered = true;
                                let w = bar_width(settings);
                                let h = if bar.last_h > 0 {
                                    bar.last_h
                                } else {
                                    DEFAULT_BAR_HEIGHT
                                };
                                render_layered_bar(
                                    bar.hwnd,
                                    w,
                                    h,
                                    true,
                                    light_taskbar,
                                    settings,
                                    cpu_pct,
                                    ram_pct,
                                    gpu_pct,
                                    label_font,
                                    value_font,
                                );
                            }
                        }
                    }
                }
            });
            0
        }
        WM_MOUSELEAVE => {
            APP.with(|cell| {
                if let Ok(mut borrow) = cell.try_borrow_mut() {
                    if let Some(state) = borrow.as_mut() {
                        let settings = &state.settings;
                        let cpu_pct = state.cpu_pct;
                        let ram_pct = state.ram_pct;
                        let gpu_pct = state.gpu_pct;
                        let light_taskbar = state.light_taskbar;
                        let label_font = state.label_font;
                        let value_font = state.value_font;
                        if let Some(bar) = state.bars.iter_mut().find(|b| b.hwnd == hwnd) {
                            if bar.hovered {
                                bar.hovered = false;
                                let w = bar_width(settings);
                                let h = if bar.last_h > 0 {
                                    bar.last_h
                                } else {
                                    DEFAULT_BAR_HEIGHT
                                };
                                render_layered_bar(
                                    bar.hwnd,
                                    w,
                                    h,
                                    false,
                                    light_taskbar,
                                    settings,
                                    cpu_pct,
                                    ram_pct,
                                    gpu_pct,
                                    label_font,
                                    value_font,
                                );
                            }
                        }
                    }
                }
            });
            0
        }
        WM_LBUTTONUP => {
            APP.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    if state.dragging {
                        state.dragging = false;
                        state.drag_hwnd = null_mut();
                        state.settings.save();
                    }
                }
            });
            ReleaseCapture();
            0
        }
        WM_RBUTTONUP => {
            show_context_menu(hwnd);
            0
        }
        WM_COMMAND => {
            handle_command(wparam & 0xFFFF);
            0
        }
        WM_ERASEBKGND => 1,
        WM_CAPTURECHANGED => {
            APP.with(|cell| {
                if let Ok(mut borrow) = cell.try_borrow_mut() {
                    if let Some(state) = borrow.as_mut() {
                        if state.dragging {
                            state.dragging = false;
                            state.drag_hwnd = null_mut();
                            state.settings.save();
                        }
                    }
                }
            });
            0
        }
        WM_DESTROY => 0,
        _ => {
            let mut handled = false;
            APP.with(|cell| {
                if let Ok(mut borrow) = cell.try_borrow_mut() {
                    if let Some(state) = borrow.as_mut() {
                        if state.taskbar_created_msg != 0
                            && msg == state.taskbar_created_msg
                            && hwnd == state.ctrl_hwnd
                        {
                            for b in state.bars.drain(..) {
                                if IsWindow(b.hwnd) != 0 {
                                    DestroyWindow(b.hwnd);
                                }
                            }
                            sync_bars_and_layout(state);
                            handled = true;
                        }
                    }
                }
            });
            if handled {
                0
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
    }
}

fn main() {
    unsafe {
        let mutex_name = to_wide("TraySysMonitor_Rust_SingleInstance");
        let h_mutex = CreateMutexW(null(), 1, mutex_name.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if !h_mutex.is_null() {
                CloseHandle(h_mutex);
            }
            return;
        }

        let h_inst = GetModuleHandleW(null());
        let cls_name = to_wide("TraySysMonitorBarClass");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: h_inst,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: cls_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let font_face = to_wide("Segoe UI");
        let label_font = CreateFontW(
            -11,
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            ANTIALIASED_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            font_face.as_ptr(),
        );
        let value_font = CreateFontW(
            -11,
            0,
            0,
            0,
            FW_SEMIBOLD as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            ANTIALIASED_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            font_face.as_ptr(),
        );

        let settings = Settings::load();
        let light_taskbar = is_light_taskbar();
        let mut reader = HardwareReader::new();
        let cpu_pct = reader.read_cpu_percent();
        let ram_pct = reader.read_ram_percent();
        let gpu_pct = reader.read_gpu_percent();

        let taskbar_created_msg = RegisterWindowMessageW(to_wide("TaskbarCreated").as_ptr());

        // Hidden top-level controller window for timer, TaskbarCreated broadcast, context menu & cleanup
        let ctrl_hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            cls_name.as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            h_inst,
            null(),
        );
        SetTimer(ctrl_hwnd, TIMER_ID, TIMER_MS, None);

        APP.with(|cell| {
            let mut state = AppState {
                settings,
                reader,
                cpu_pct,
                ram_pct,
                gpu_pct,
                bars: Vec::new(),
                monitors: Vec::new(),
                h_inst,
                ctrl_hwnd,
                taskbar_created_msg,
                menu_monitor_index: 0,
                status_logged: false,
                light_taskbar,
                label_font,
                value_font,
                dragging: false,
                drag_hwnd: null_mut(),
                drag_start_x: 0,
                drag_start_offset: 0,
            };
            sync_bars_and_layout(&mut state);
            *cell.borrow_mut() = Some(state);
        });

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        APP.with(|cell| {
            if let Some(mut state) = cell.borrow_mut().take() {
                for b in state.bars.drain(..) {
                    if IsWindow(b.hwnd) != 0 {
                        DestroyWindow(b.hwnd);
                    }
                }
                DeleteObject(state.label_font as _);
                DeleteObject(state.value_font as _);
            }
        });
        if !ctrl_hwnd.is_null() {
            DestroyWindow(ctrl_hwnd);
        }
        if !h_mutex.is_null() {
            CloseHandle(h_mutex);
        }
    }
}
