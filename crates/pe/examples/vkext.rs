//! What Vulkan does the title's process actually get, when it goes through Wine?
//!
//! ```text
//! PATH=$HOME/.cargo/bin:$PATH cargo xwin build --release --offline \
//!     --target x86_64-pc-windows-msvc -p pe --example vkext
//! WINEPREFIX=/Data/Scarlet/foundation/.wine-probe WINEDEBUG=-all wine \
//!     target/x86_64-pc-windows-msvc/release/examples/vkext.exe
//! ```
//!
//! # Why this exists
//!
//! The design rests on importing host memory into the card: one pool in host RAM, sampled where it
//! lies, copies deleted. Measured natively, this driver does all of it. But if the layer runs under
//! Wine, every Vulkan call the title makes goes through winevulkan first, and winevulkan is a
//! translation layer with its own idea of which extensions and which handle types exist. A design
//! that is expressible natively and not through the translation is not expressible.
//!
//! # Why the obvious check is wrong
//!
//! `strings` on winevulkan answers nothing. Its binary carries 253 `VK_*` names because they come
//! from the generated registry tables, and among them are `VK_QCOM_render_pass_shader_resolve` and
//! `VK_NV_optical_flow`, which Wine does not implement. Presence of a name there is presence of a
//! string, nothing more — which is exactly the mistake this file replaced. The only thing that
//! answers the question is the loader itself, asked the same way an application asks it.
//!
//! # What it costs
//!
//! Nothing that matters. Extension enumeration allocates no device memory; an instance is created
//! with no extensions and no layers, and this process releases it on exit. It is the same class of
//! query as `spike/uma-probe.c`, and it is run only when no game is running.
//!
//! It never launches the title, and it asks the loader rather than the source.

#[cfg(windows)]
use std::ffi::c_void;

/// The extensions the design leans on, and what each one is for. Anything here that comes back
/// absent is not a detail to work around: it changes the shape of the layer.
#[cfg(windows)]
const WANTED: &[(&str, &str)] = &[
    ("VK_EXT_external_memory_host", "sample host RAM where it lies"),
    ("VK_KHR_external_memory_fd", "import by fd instead"),
    ("VK_EXT_external_memory_dma_buf", "import a dma-buf instead"),
    ("VK_EXT_map_memory_placed", "map a device allocation at an address we chose"),
    ("VK_EXT_memory_budget", "ask how much of the card is really ours"),
    ("VK_EXT_memory_priority", "say what must stay resident"),
    (
        "VK_EXT_pageable_device_local_memory",
        "let the driver move card memory out",
    ),
    ("VK_KHR_external_memory_win32", "the Windows-shaped import"),
];

/// `VkExtensionProperties`: a 256-byte name and a version. Declared by hand because the point of
/// this probe is to depend on nothing but the ABI the title sees.
#[cfg(windows)]
#[derive(Clone)]
#[repr(C)]
struct ExtensionProperties {
    name: [i8; 256],
    spec_version: u32,
}

/// `VkInstanceCreateInfo` with nothing enabled. `sType` is 1; the rest are counts of zero and
/// pointers that go with them, which is the smallest thing the loader will accept.
#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct InstanceCreateInfo {
    s_type: u32,
    next: *const c_void,
    flags: u32,
    application_info: *const c_void,
    layer_count: u32,
    layer_names: *const *const i8,
    extension_count: u32,
    extension_names: *const *const i8,
}

#[cfg(windows)]
impl InstanceCreateInfo {
    /// The default has to say what structure it is, or the loader rejects it.
    fn default() -> InstanceCreateInfo {
        InstanceCreateInfo {
            s_type: 1,
            ..unsafe { std::mem::zeroed() }
        }
    }
}

/// The size the loader expects is not checked by it, but a wrong layout here would be read as a
/// malformed structure, so it is pinned: eight fields, four of them pointers on this ABI.
#[cfg(windows)]
const _: () = assert!(std::mem::size_of::<InstanceCreateInfo>() == 64);

#[cfg(windows)]
unsafe extern "system" {
    fn LoadLibraryA(name: *const i8) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const i8) -> *mut c_void;
}

#[cfg(windows)]
fn cstr(name: &str) -> Vec<i8> {
    let mut v: Vec<i8> = name.bytes().map(|b| b as i8).collect();
    v.push(0);
    v
}

/// The name out of the fixed array, stopping at the NUL rather than trusting it to be there.
#[cfg(windows)]
fn name(ext: &ExtensionProperties) -> String {
    let bytes: Vec<u8> = ext
        .name
        .iter()
        .take_while(|b| **b != 0)
        .map(|b| *b as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Ask one entry point for the extensions behind it: count first, then the names.
///
/// `layer` is null, which asks for everything the loader offers rather than what a layer adds.
#[cfg(windows)]
unsafe fn enumerate(
    proc: *mut c_void,
    physical: *mut c_void,
    layer: *const i8,
) -> (i32, Vec<String>) {
    // The two shapes differ in one argument, and both are called through the same pointer here
    // because the probe holds whatever `GetProcAddress` handed back.
    let list_instance: unsafe extern "system" fn(*const i8, *mut u32, *mut ExtensionProperties) -> i32 =
        unsafe { std::mem::transmute(proc) };
    let list_device: unsafe extern "system" fn(
        *mut c_void,
        *const i8,
        *mut u32,
        *mut ExtensionProperties,
    ) -> i32 = unsafe { std::mem::transmute(proc) };

    let mut count = 0u32;
    let hr = if physical.is_null() {
        unsafe { list_instance(layer, &mut count, std::ptr::null_mut()) }
    } else {
        unsafe { list_device(physical, layer, &mut count, std::ptr::null_mut()) }
    };
    if hr != 0 || count == 0 {
        return (hr, Vec::new());
    }
    let mut out = vec![
        ExtensionProperties {
            name: [0; 256],
            spec_version: 0,
        };
        count as usize
    ];
    let mut have = count;
    let hr = if physical.is_null() {
        unsafe { list_instance(layer, &mut have, out.as_mut_ptr()) }
    } else {
        unsafe { list_device(physical, layer, &mut have, out.as_mut_ptr()) }
    };
    if hr != 0 {
        return (hr, Vec::new());
    }
    (hr, out.iter().take(have as usize).map(name).collect())
}

#[cfg(not(windows))]
fn main() {
    println!("this probe is a Windows program; build it with `cargo xwin --target x86_64-pc-windows-msvc`");
    println!("run it under wine, where the question is what winevulkan answers.");
}

#[cfg(windows)]
fn main() {
    let mut failures = 0usize;
    let vulkan = cstr("vulkan-1.dll");
    // SAFETY: our own null-terminated name. A null return is handled below.
    let module = unsafe { LoadLibraryA(vulkan.as_ptr()) };
    if module.is_null() {
        println!("FAIL  vulkan-1.dll did not load; there is no Vulkan in this prefix");
        std::process::exit(1);
    }
    println!("ok    vulkan-1.dll loaded — under wine that is winevulkan, and that is the point");

    let gpa = cstr("vkGetInstanceProcAddr");
    // SAFETY: our own name, in a module we loaded.
    let at = unsafe { GetProcAddress(module, gpa.as_ptr()) };
    if at.is_null() {
        println!("FAIL  vkGetInstanceProcAddr is not exported");
        std::process::exit(1);
    }
    // SAFETY: the function is what its name says.
    let get_proc: unsafe extern "system" fn(*mut c_void, *const i8) -> *mut c_void =
        unsafe { std::mem::transmute(at) };

    // The instance-level list, which is what the loader offers before any device is chosen.
    let inst_name = cstr("vkEnumerateInstanceExtensionProperties");
    // SAFETY: our own name, and the result is checked for null.
    let list = unsafe { get_proc(std::ptr::null_mut(), inst_name.as_ptr()) };
    if list.is_null() {
        println!("FAIL  vkEnumerateInstanceExtensionProperties is not reachable");
        std::process::exit(1);
    }
    let (_, instance_exts) = unsafe { enumerate(list, std::ptr::null_mut(), std::ptr::null()) };
    println!(
        "ok    the loader offers {} instance extensions",
        instance_exts.len()
    );

    // An instance with nothing enabled, so the device list is the loader's own view. A null
    // create-info is not accepted here, so the structure is spelled out: seven fields, and every
    // count zero because the probe enables nothing.
    let create_name = cstr("vkCreateInstance");
    // SAFETY: as above.
    let create: unsafe extern "system" fn(*const InstanceCreateInfo, *const c_void, *mut *mut c_void) -> i32 =
        unsafe { std::mem::transmute(get_proc(std::ptr::null_mut(), create_name.as_ptr())) };
    let info = InstanceCreateInfo::default();
    let mut instance: *mut c_void = std::ptr::null_mut();
    // SAFETY: `create` is the entry point, `info` is a valid empty create-info, and the out pointer
    // is a slot for one pointer.
    let hr = unsafe { create(&info, std::ptr::null(), &mut instance) };
    if hr != 0 || instance.is_null() {
        println!("FAIL  vkCreateInstance returned {hr:#x}");
        failures += 1;
    } else {
        println!("ok    an instance with no extensions and no layers came up");

        let phys_name = cstr("vkEnumeratePhysicalDevices");
        // SAFETY: as above.
        let list_phys: unsafe extern "system" fn(*mut c_void, *mut u32, *mut *mut c_void) -> i32 =
            unsafe { std::mem::transmute(get_proc(instance, phys_name.as_ptr())) };
        let mut count = 0u32;
        // SAFETY: the instance is live.
        unsafe { list_phys(instance, &mut count, std::ptr::null_mut()) };
        if count == 0 {
            println!("FAIL  no physical device under this prefix");
            failures += 1;
        } else {
            let mut handles = vec![std::ptr::null_mut::<c_void>(); count as usize];
            // SAFETY: the instance is live and the slice is `count` long.
            unsafe { list_phys(instance, &mut count, handles.as_mut_ptr()) };

            let props_name = cstr("vkGetPhysicalDeviceProperties");
            // SAFETY: as above.
            let get_props: unsafe extern "system" fn(*mut c_void, *mut u8) =
                unsafe { std::mem::transmute(get_proc(instance, props_name.as_ptr())) };
            // `VkPhysicalDeviceProperties` is version, driver, vendor, device and type as five u32,
            // then a 256-byte name: offset 20, and read as bytes so no alignment is assumed.
            let mut raw = vec![0u8; 1024];
            // SAFETY: 1024 bytes is far more than the header of the struct, and the pointer is ours.
            unsafe { get_props(handles[0], raw.as_mut_ptr()) };
            let device_name = {
                let bytes: Vec<u8> = raw[20..]
                    .iter()
                    .take_while(|b| **b != 0)
                    .copied()
                    .collect();
                String::from_utf8_lossy(&bytes).into_owned()
            };
            println!("ok    device 0 of {count}: {device_name:?}");

            let dev_name = cstr("vkEnumerateDeviceExtensionProperties");
            // SAFETY: as above.
            let list_dev = unsafe { get_proc(instance, dev_name.as_ptr()) };
            let (_, device_exts) = if list_dev.is_null() {
                println!("FAIL  vkEnumerateDeviceExtensionProperties is not reachable");
                failures += 1;
                (0, Vec::new())
            } else {
                // SAFETY: the physical device handle came from the loader a moment ago.
                unsafe { enumerate(list_dev, handles[0], std::ptr::null()) }
            };
            println!("ok    the device offers {} extensions", device_exts.len());

            println!("--- what the design asks for, as this process is answered:");
            for (ext, why) in WANTED {
                let spec = device_exts
                    .iter()
                    .find(|e| e == ext)
                    .map(|_| "yes")
                    .unwrap_or("NO");
                // An extension present only at instance level is a different answer, and saying
                // which level it came from is the difference between a plan and a dead end.
                let at_instance = instance_exts.iter().any(|e| e == ext);
                if spec == "NO" && !at_instance {
                    println!("  absent  {ext:<40} {why}");
                    failures += 1;
                } else if spec == "NO" {
                    println!("  instance-only  {ext:<34} {why}");
                    failures += 1;
                } else {
                    println!("  present {ext:<40} {why}");
                }
            }
        }
    }

    if failures == 0 {
        println!("\nthe copy-free design is expressible through this Vulkan");
    } else {
        println!("\n{failures} of what the design asks for is not offered here");
    }
}
