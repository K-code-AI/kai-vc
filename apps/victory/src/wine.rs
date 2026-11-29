//! What a run under Wine (Proton included) stands on, logged once at the
//! start: the Wine build, the host kernel, the vkd3d-proton and dxvk-nvapi
//! versions, the driver's DLSS library and `vm.max_map_count`. Reports from
//! Linux are otherwise hard to compare; these are the parts known to matter
//! (docs/linux-proton.md, docs/proton-plan.md).

use std::ffi::{CStr, c_char, c_void};
use std::path::Path;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *const c_void;
}

/// An export of Wine's ntdll by name (`None` on Windows).
fn ntdll_export(name: &CStr) -> Option<*const c_void> {
    let ntdll: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
    // SAFETY: both names end in NUL; ntdll is loaded in every process.
    let f = unsafe {
        let module = GetModuleHandleW(ntdll.as_ptr());
        if module.is_null() {
            return None;
        }
        GetProcAddress(module, name.as_ptr().cast())
    };
    (!f.is_null()).then_some(f)
}

/// A C string Wine hands out (static, owned by ntdll), as text.
fn text(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated string that ntdll keeps for the process's life.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// `wine_get_build_id()`: e.g. "wine-11.0 (Staging)" or a Proton build's own name.
fn build_id() -> String {
    let Some(f) = ntdll_export(c"wine_get_build_id") else { return String::new() };
    // SAFETY: Wine's `const char *wine_get_build_id(void)`.
    let f = unsafe { std::mem::transmute::<*const c_void, extern "C" fn() -> *const c_char>(f) };
    text(f())
}

/// `wine_get_version()`: e.g. "11.0".
fn version() -> String {
    let Some(f) = ntdll_export(c"wine_get_version") else { return String::new() };
    // SAFETY: Wine's `const char *wine_get_version(void)`.
    let f = unsafe { std::mem::transmute::<*const c_void, extern "C" fn() -> *const c_char>(f) };
    text(f())
}

/// `wine_get_host_version()`: the host's system name and kernel release.
fn host() -> String {
    let Some(f) = ntdll_export(c"wine_get_host_version") else { return String::new() };
    // SAFETY: Wine's `void wine_get_host_version(const char **sysname, const char **release)`.
    let f = unsafe { std::mem::transmute::<*const c_void, extern "C" fn(*mut *const c_char, *mut *const c_char)>(f) };
    let (mut sysname, mut release) = (std::ptr::null(), std::ptr::null());
    f(&mut sysname, &mut release);
    format!("{} {}", text(sysname), text(release)).trim().to_owned()
}

/// What a DLL in the prefix's System32 is: the version string its build
/// embeds (vkd3d-proton: "v3.1-1-g8293130eb-..." or "3.1.0"; dxvk-nvapi:
/// "v0.9.3"), "Wine's own" for one of Wine's built-in stand-ins, "missing",
/// or "unknown".
fn dll_version(path: &Path, declared_first: bool) -> String {
    let Ok(bytes) = std::fs::read(path) else { return "missing".to_owned() };
    if memchr::memmem::find(&bytes, b"Wine builtin DLL").is_some() {
        return "Wine's own".to_owned();
    }
    version_in(&bytes, declared_first).unwrap_or_else(|| "unknown".to_owned())
}

/// The version a DLL's build embeds. `declared_first` (vkd3d-proton): its
/// declared "x.y.z" first, then the git description beside it where there is
/// one ("3.2.0 (v3.1-83-gcae8353ed)": GE-Proton builds vkd3d-proton 3.2 from a
/// tree described from the 3.1 tag). Otherwise (dxvk-nvapi, whose "x.y.z"
/// strings are not its own version) the git description, else an "x.y.z".
fn version_in(bytes: &[u8], declared_first: bool) -> Option<String> {
    let strings = || {
        bytes
            .split(|&b| b == 0)
            .filter(|s| (3..64).contains(&s.len()) && s.iter().all(|b| b.is_ascii_graphic()))
            .filter_map(|s| std::str::from_utf8(s).ok())
    };
    let numbered = |s: &str| {
        let mut parts = s.splitn(3, '.');
        let major = parts.next().is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        let minor = parts.next().is_some_and(|p| p.bytes().next().is_some_and(|b| b.is_ascii_digit()));
        major && minor
    };
    let described = strings().find(|s| s.strip_prefix('v').is_some_and(numbered));
    let declared = strings()
        .find(|s| s.split('.').count() == 3 && s.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())));
    match (declared, described) {
        (Some(declared), Some(described)) if declared_first => Some(format!("{declared} ({described})")),
        (declared, described) => described.or(declared).map(str::to_owned),
    }
}

/// The vkd3d-proton releases known to fail with this layer on NVIDIA.
/// Judged by the declared version where [`version_in`] found one.
fn vkd3d_known_bad(version: &str) -> bool {
    let version = version.split(' ').next().unwrap_or(version);
    let v = version.strip_prefix('v').unwrap_or(version);
    // 3.1: NVIDIA's shader compiler took an illegal instruction building two
    // translated compute shaders (docs/linux-proton.md); 3.2 built them.
    v == "3.1" || v.starts_with("3.1.") || v.starts_with("3.1-")
}

/// Logs what the run stands on, if it runs under Wine.
pub(crate) fn report() {
    if !crate::on_wine() {
        return;
    }
    let system = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap_or_else(|| r"C:\windows".into());
    let system32 = system.join("system32");
    let vkd3d = dll_version(&system32.join("d3d12core.dll"), true);
    let nvapi = dll_version(&system32.join("nvapi64.dll"), false);
    // Proton copies the driver's DLSS library in with PROTON_ENABLE_NVAPI=1.
    let nvngx = system32.join("nvngx.dll").is_file();
    // Wine's Z: drive is the host's whole file system.
    let max_map_count: Option<u64> =
        std::fs::read_to_string(r"Z:\proc\sys\vm\max_map_count").ok().and_then(|s| s.trim().parse().ok());
    let proton = std::env::var("PROTONPATH").or_else(|_| std::env::var("STEAM_COMPAT_TOOL_PATHS")).unwrap_or_default();
    tracing::info!(
        wine = %version(),
        build = %build_id(),
        host = %host(),
        proton = %proton,
        vkd3d_proton = %vkd3d,
        dxvk_nvapi = %nvapi,
        nvngx,
        max_map_count = max_map_count.map_or("?".to_owned(), |n| n.to_string()),
        "running under Wine"
    );
    if vkd3d_known_bad(&vkd3d) {
        tracing::warn!(
            vkd3d_proton = %vkd3d,
            "this vkd3d-proton crashed NVIDIA's shader compiler with the game's shaders; use a Proton with vkd3d-proton 3.2 or later"
        );
    }
    if vkd3d == "Wine's own" {
        tracing::warn!("Direct3D 12 is Wine's own, not vkd3d-proton (PROTON_USE_WINED3D?): the game needs vkd3d-proton");
    }
    if nvapi == "missing" || nvapi == "Wine's own" || !nvngx {
        tracing::info!(
            dxvk_nvapi = %nvapi,
            nvngx,
            "no NVAPI or no nvngx.dll: DLSS and DLSS frame generation are unavailable (set PROTON_ENABLE_NVAPI=1 on NVIDIA)"
        );
    }
    if let Some(n) = max_map_count.filter(|&n| n < 1_000_000) {
        tracing::warn!(
            max_map_count = n,
            "vm.max_map_count is low; the process can die without a word when Wine maps past it (sysctl vm.max_map_count=1048576)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_the_declared_version_then_the_description() {
        let dll = b"\0junk\x003.2.0\0hello world\0v3.1-83-gcae8353ed-GE-Proton(dirty)+\0";
        assert_eq!(version_in(dll, true).as_deref(), Some("3.2.0 (v3.1-83-gcae8353ed-GE-Proton(dirty)+)"));
        assert_eq!(version_in(b"\0DXVK-NVAPI \x0014.0.0\0v0.9.3\0", false).as_deref(), Some("v0.9.3"));
    }

    #[test]
    fn falls_back_to_a_plain_version() {
        assert_eq!(version_in(b"\0vulkan\x001.2\x003.1.0\0", true).as_deref(), Some("3.1.0"));
        assert_eq!(version_in(b"\0nothing here\0", true), None);
    }

    #[test]
    fn knows_the_bad_vkd3d_proton() {
        assert!(vkd3d_known_bad("v3.1-1-g8293130eb-GE-Proton(dirty)+"));
        assert!(vkd3d_known_bad("3.1.0"));
        assert!(!vkd3d_known_bad("3.2.0"));
        assert!(!vkd3d_known_bad("v3.10"));
        // GE-Proton11-14: 3.2, described from the 3.1 tag.
        assert!(!vkd3d_known_bad("3.2.0 (v3.1-83-gcae8353ed-GE-Proton(dirty)+)"));
        assert!(vkd3d_known_bad("3.1.0 (v3.1-1-g8293130eb-GE-Proton(dirty)+)"));
    }
}
