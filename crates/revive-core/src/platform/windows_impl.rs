//! Windows implementation of the platform layer.
use super::*;
use std::{ffi::c_void, os::windows::fs::MetadataExt, path::Path};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Security::Credentials::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::EventLog::*;
use windows::Win32::System::Performance::*;
use windows::Win32::System::SystemInformation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use winreg::{enums::*, RegKey};

pub struct WinRegistry;

fn hive(h: Hive) -> RegKey {
    RegKey::predef(match h {
        Hive::LocalMachine => HKEY_LOCAL_MACHINE,
        Hive::CurrentUser => HKEY_CURRENT_USER,
    })
}

impl WinRegistry {
    fn open(h: Hive, path: &str) -> Option<RegKey> {
        // Always the 64-bit view; 32-bit keys are addressed through WOW6432Node explicitly.
        hive(h).open_subkey_with_flags(path, KEY_READ | KEY_WOW64_64KEY).ok()
    }
}

impl Registry for WinRegistry {
    fn get(&self, h: Hive, path: &str, name: &str) -> Option<String> {
        let k = Self::open(h, path)?;
        k.get_value::<String, _>(name)
            .ok()
            .or_else(|| k.get_value::<u32, _>(name).ok().map(|v| v.to_string()))
            .or_else(|| k.get_value::<u64, _>(name).ok().map(|v| v.to_string()))
            .or_else(|| k.get_value::<Vec<String>, _>(name).ok().map(|v| v.join("\n")))
    }
    fn subkeys(&self, h: Hive, path: &str) -> Vec<String> {
        Self::open(h, path).map(|k| k.enum_keys().flatten().collect()).unwrap_or_default()
    }
    fn value_names(&self, h: Hive, path: &str) -> Vec<String> {
        Self::open(h, path).map(|k| k.enum_values().flatten().map(|(n, _)| n).collect()).unwrap_or_default()
    }
    fn set(&self, h: Hive, path: &str, name: &str, value: &str) -> anyhow::Result<()> {
        let (k, _) = hive(h).create_subkey_with_flags(path, KEY_WRITE | KEY_WOW64_64KEY)?;
        Ok(k.set_value(name, &value.to_string())?)
    }
    fn delete(&self, h: Hive, path: &str, name: &str) -> anyhow::Result<()> {
        let k = hive(h).open_subkey_with_flags(path, KEY_WRITE | KEY_WOW64_64KEY)?;
        Ok(k.delete_value(name)?)
    }
}

fn known(id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const c_void));
        s.map(PathBuf::from)
    }
}

fn drives() -> Vec<Drive> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let root = format!("{}:\\", (b'A' + i) as char);
            let h = HSTRING::from(root.as_str());
            let kind = match unsafe { GetDriveTypeW(&h) } {
                3 => DriveKind::Fixed,
                2 => DriveKind::Removable,
                _ => return None, // network, optical, RAM disks
            };
            let (mut free, mut total) = (0u64, 0u64);
            unsafe { GetDiskFreeSpaceExW(&h, Some(&mut free), Some(&mut total), None) }.ok()?;
            Some(Drive { root: root.into(), kind, free, total })
        })
        .collect()
}

pub fn host_env() -> HostEnv {
    let var = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let home = known(&FOLDERID_Profile).or_else(|| var("USERPROFILE")).unwrap_or_else(|| "C:\\".into());
    let local = known(&FOLDERID_LocalAppData).unwrap_or_else(|| home.join("AppData\\Local"));
    let mut pf: Vec<PathBuf> = ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"].iter().filter_map(|k| var(k)).collect();
    pf.sort();
    pf.dedup();
    HostEnv {
        documents: known(&FOLDERID_Documents).unwrap_or_else(|| home.join("Documents")),
        roaming: known(&FOLDERID_RoamingAppData).unwrap_or_else(|| home.join("AppData\\Roaming")),
        program_data: known(&FOLDERID_ProgramData).unwrap_or_else(|| "C:\\ProgramData".into()),
        program_files: pf,
        windows: var("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()),
        desktop: [known(&FOLDERID_Desktop), known(&FOLDERID_PublicDesktop)].into_iter().flatten().collect(),
        start_menu: [known(&FOLDERID_Programs), known(&FOLDERID_CommonPrograms)].into_iter().flatten().collect(),
        drives: drives(),
        // Not "REVIVE": that is where the installer puts the program.
        data: var("REVIVE_DATA").unwrap_or_else(|| local.join("REVIVE Data")),
        scan_processes: true,
        registry: Arc::new(WinRegistry),
        local,
        home,
    }
}

pub fn memory() -> Memory {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut m) }.is_err() {
        return Memory::default();
    }
    Memory { total_ram: m.ullTotalPhys, free_ram: m.ullAvailPhys, commit_limit: m.ullTotalPageFile, commit_free: m.ullAvailPageFile }
}

pub fn gpus() -> Vec<Gpu> {
    let mut out: Vec<Gpu> = vec![];
    unsafe {
        if let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() {
            let mut i = 0;
            while let Ok(a) = f.EnumAdapters1(i) {
                i += 1;
                let Ok(d) = a.GetDesc1() else { continue };
                if d.Flags & 2 != 0 {
                    continue; // DXGI_ADAPTER_FLAG_SOFTWARE
                }
                let end = d.Description.iter().position(|c| *c == 0).unwrap_or(d.Description.len());
                let name = String::from_utf16_lossy(&d.Description[..end]);
                if !out.iter().any(|g| g.name == name) {
                    out.push(Gpu { name, dedicated_vram: d.DedicatedVideoMemory as u64, ..Default::default() });
                }
            }
        }
    }
    let class = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    for k in WinRegistry.subkeys(Hive::LocalMachine, class) {
        let p = format!("{class}\\{k}");
        let Some(desc) = WinRegistry.get(Hive::LocalMachine, &p, "DriverDesc") else { continue };
        for g in out.iter_mut().filter(|g| g.name.trim() == desc.trim()) {
            g.driver_version = WinRegistry.get(Hive::LocalMachine, &p, "DriverVersion");
            g.driver_date = WinRegistry.get(Hive::LocalMachine, &p, "DriverDate");
        }
    }
    out
}

pub fn event_log(channel: &str, query: &str, max: usize) -> anyhow::Result<Vec<EventLogEntry>> {
    unsafe {
        let q = EvtQuery(None, &HSTRING::from(channel), &HSTRING::from(query), EvtQueryChannelPath.0 | EvtQueryReverseDirection.0)?;
        let mut out = vec![];
        'outer: loop {
            let mut handles = [0isize; 32];
            let mut n = 0u32;
            if EvtNext(q, &mut handles, 2000, 0, &mut n).is_err() || n == 0 {
                break;
            }
            for (i, h) in handles[..n as usize].iter().enumerate() {
                let ev = EVT_HANDLE(*h);
                let (mut used, mut props) = (0u32, 0u32);
                let _ = EvtRender(None, ev, EvtRenderEventXml.0, 0, None, &mut used, &mut props);
                let mut buf = vec![0u16; used as usize / 2 + 1];
                if EvtRender(None, ev, EvtRenderEventXml.0, (buf.len() * 2) as u32, Some(buf.as_mut_ptr() as *mut c_void), &mut used, &mut props).is_ok() {
                    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
                    out.push(EventLogEntry { xml: String::from_utf16_lossy(&buf[..end]) });
                }
                let _ = EvtClose(ev);
                if out.len() >= max {
                    for rest in &handles[i + 1..n as usize] {
                        let _ = EvtClose(EVT_HANDLE(*rest));
                    }
                    break 'outer;
                }
            }
        }
        let _ = EvtClose(q);
        Ok(out)
    }
}

pub fn open_uri(uri: &str) -> anyhow::Result<()> {
    let r = unsafe { ShellExecuteW(None, windows::core::w!("open"), &HSTRING::from(uri), None, None, SW_SHOWNORMAL) };
    // ShellExecute reports success as a value above 32.
    anyhow::ensure!(r.0 as isize > 32, "Windows could not open {uri} (code {})", r.0 as isize);
    Ok(())
}

struct WinQuery {
    pids: Vec<u32>,
    windows: Vec<HWND>,
}

unsafe extern "system" fn collect(h: HWND, l: LPARAM) -> windows::core::BOOL {
    let q = &mut *(l.0 as *mut WinQuery);
    let mut pid = 0u32;
    GetWindowThreadProcessId(h, Some(&mut pid));
    if q.pids.contains(&pid) && IsWindowVisible(h).as_bool() {
        q.windows.push(h);
    }
    true.into()
}

fn windows_of(pids: &[u32]) -> Vec<HWND> {
    let mut q = WinQuery { pids: pids.to_vec(), windows: vec![] };
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&mut q as *mut _ as isize)) };
    q.windows
}

pub fn window_state(pids: &[u32]) -> WindowState {
    let w = windows_of(pids);
    if w.is_empty() {
        WindowState::NoWindow
    } else if w.iter().any(|h| unsafe {
        // IsHungAppWindow only reacts after five seconds, so also ask the window directly.
        IsHungAppWindow(*h).as_bool() || SendMessageTimeoutW(*h, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 1500, None).0 == 0
    }) {
        WindowState::Hung
    } else {
        WindowState::Responding
    }
}

pub fn window_titles(pids: &[u32]) -> Vec<String> {
    windows_of(pids)
        .into_iter()
        .map(|h| {
            let mut b = [0u16; 256];
            let n = unsafe { GetWindowTextW(h, &mut b) };
            String::from_utf16_lossy(&b[..n.max(0) as usize])
        })
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn close_windows(pids: &[u32]) {
    for h in windows_of(pids) {
        let _ = unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

/// Keeps a handle open so the exit code stays readable after the process ends.
pub struct ExitWatch(HANDLE);
unsafe impl Send for ExitWatch {}
impl ExitWatch {
    pub fn open(pid: u32) -> Option<Self> {
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid) }.ok().map(ExitWatch)
    }
    pub fn exit_code(&self) -> Option<u32> {
        unsafe {
            if WaitForSingleObject(self.0, 0) != WAIT_OBJECT_0 {
                return None;
            }
            let mut code = 0;
            GetExitCodeProcess(self.0, &mut code).ok()?;
            Some(code)
        }
    }
}
impl Drop for ExitWatch {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// GPU utilisation (percent) and dedicated VRAM (bytes) of one process, from the
/// same performance counters Task Manager uses.
pub fn gpu_usage(pid: u32) -> (Option<f32>, Option<u64>) {
    fn sum(path: &str, two_samples: bool) -> Option<f64> {
        unsafe {
            let mut q = Default::default();
            if PdhOpenQueryW(None, 0, &mut q) != 0 {
                return None;
            }
            let mut c = Default::default();
            let mut result = None;
            if PdhAddEnglishCounterW(q, &HSTRING::from(path), 0, &mut c) == 0 && PdhCollectQueryData(q) == 0 {
                if two_samples {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    PdhCollectQueryData(q);
                }
                let (mut size, mut count) = (0u32, 0u32);
                PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, None);
                if size > 0 {
                    // u64 storage keeps the item array correctly aligned.
                    let mut buf = vec![0u64; size as usize / 8 + 1];
                    let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
                    if PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items)) == 0 {
                        let s = std::slice::from_raw_parts(items, count as usize);
                        result = Some(s.iter().map(|i| i.FmtValue.Anonymous.doubleValue).sum());
                    }
                }
            }
            PdhCloseQuery(q);
            result
        }
    }
    (
        sum(&format!("\\GPU Engine(pid_{pid}_*engtype_3D)\\Utilization Percentage"), true).map(|v| v as f32),
        sum(&format!("\\GPU Process Memory(pid_{pid}_*)\\Dedicated Usage"), false).map(|v| v as u64),
    )
}

pub fn cred_set(name: &str, secret: &str) -> anyhow::Result<()> {
    let mut target: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut user: Vec<u16> = "REVIVE".encode_utf16().chain([0]).collect();
    let mut blob = secret.as_bytes().to_vec();
    let c = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target.as_mut_ptr()),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: PWSTR(user.as_mut_ptr()),
        ..Default::default()
    };
    unsafe { CredWriteW(&c, 0) }?;
    Ok(())
}

pub fn cred_get(name: &str) -> Option<String> {
    unsafe {
        let mut p = std::ptr::null_mut();
        let t = HSTRING::from(name);
        CredReadW(PCWSTR(t.as_ptr()), CRED_TYPE_GENERIC, None, &mut p).ok()?;
        let c = &*p;
        let s = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec();
        CredFree(p as *const c_void);
        String::from_utf8(s).ok()
    }
}

pub fn cred_delete(name: &str) -> anyhow::Result<()> {
    if cred_get(name).is_some() {
        unsafe { CredDeleteW(&HSTRING::from(name), CRED_TYPE_GENERIC, None) }?;
    }
    Ok(())
}

pub fn is_elevated() -> bool {
    unsafe { IsUserAnAdmin() }.as_bool()
}

pub fn is_reparse_point(p: &Path) -> bool {
    std::fs::symlink_metadata(p).map(|m| m.file_attributes() & 0x400 != 0).unwrap_or(false)
}

/// Runs `f` with this process limited to one core. A process started by `f`
/// inherits that from its first instruction on; REVIVE gets its cores back.
pub fn on_one_core<T>(f: impl FnOnce() -> T) -> T {
    let (mut own, mut all) = (0usize, 0usize);
    unsafe {
        let me = GetCurrentProcess();
        let limited = GetProcessAffinityMask(me, &mut own, &mut all).is_ok() && own != 0 && SetProcessAffinityMask(me, own & own.wrapping_neg()).is_ok();
        let r = f();
        if limited {
            let _ = SetProcessAffinityMask(me, own);
        }
        r
    }
}

/// For failures that happen before there is a window to show them in.
pub fn error_box(text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    unsafe { MessageBoxW(None, &HSTRING::from(text), windows::core::w!("REVIVE"), MB_OK | MB_ICONERROR) };
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keys_are_stored_and_removed() {
        let n = "REVIVE/self-test";
        cred_set(n, "sk-test-123").unwrap();
        assert_eq!(cred_get(n).as_deref(), Some("sk-test-123"));
        cred_delete(n).unwrap();
        assert_eq!(cred_get(n), None);
    }
}
