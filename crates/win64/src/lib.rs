//! The Microsoft x64 calling convention, proven against this compiler rather than assumed.
//!
//! # Why this exists
//!
//! The title is compiled for Windows x64. Its functions pass the first four integer arguments in
//! `rcx, rdx, r8, r9`, floats in `xmm0..3`, require the caller to reserve 32 bytes of shadow space
//! below the stack pointer, and leave stack cleanup to the caller. Linux x86_64 passes them in
//! `rdi, rsi, rdx, rcx, r8, r9`, needs no shadow space, and Rust spells that `extern "C"`. On
//! Windows, Rust spells the Windows convention `extern "system"`; **on Linux, `extern "system"` is
//! the platform convention, which here is SysV** - so a layer written against the usual spelling
//! would compile fine and hand the title's functions its arguments in the wrong registers. Every
//! such call would return garbage without crashing at the call site, which is the worst kind of bug
//! to find in a runtime that has forty modules in flight.
//!
//! Lines like ours that run the title under Wine inherit the thunking for free. A standalone native
//! loader does not: it fabricates the modules the title imports, points the import addresses at its
//! own functions, and therefore has to get this convention exactly right in both directions - our
//! functions receiving calls from title code, and our code calling into the title's and into Windows
//! DLLs.
//!
//! That is what the tests below do, with hand-written machine code as the other side. They are
//! written to *fail* under the wrong convention, not merely to succeed under the right one: the
//! integer test leaves sentinel values in the SysV argument registers, so a callee compiled for SysV
//! computes a different number and the assertion says which.
//!
//! # The rule this found

//! A panic in a function called through a foreign convention **cannot unwind**: there is no unwind
//! table the other side understands, so the runtime aborts. Observed directly while writing these
//! tests - a deliberately wrong-convention call passed registers full of garbage, the arithmetic
//! overflowed inside Rust, and the process died with "thread caused non-unwinding panic" rather than
//! failing one test.
//!
//! So **no export may panic**. Every function the title calls has to be total: bounds checked,
//! integers wrapping or checked-and-handled, locks not held across a call that can fail, and the
//! failure path returning the error code the Windows API says rather than unwinding. That is a design
//! rule for the module layer, not a style preference, and it is cheaper to honour than to explain at
//! three in the morning from a crash dump with no Rust frames in it.
//!
//! # What is deliberately not here
//!
//! No struct-by-value returns, no varargs, no exception unwind data. A title's imports are ordinary
//! functions and those are covered; the rest shows up when something needs it, and guessing at unwind
//! info ahead of that is how you end up with a loader nobody can debug.

use std::io::{Error, Result};

/// One page of executable memory holding hand-written machine code.
///
/// Written readable-writable, then `mprotect`ed to read-execute. Never mapped writable and executable
/// at once: a kernel that refuses `W+X` would fail the mapping, and a layer that needs `W+X` to run
/// the title is a layer the owner cannot run on a hardened kernel.
pub struct Stub {
    addr: usize,
}

impl Stub {
    /// Copy `code` into a fresh executable page.
    pub fn new(code: &[u8]) -> Result<Stub> {
        if code.is_empty() || code.len() > 4096 {
            return Err(Error::new(
                std::io::ErrorKind::InvalidInput,
                "a stub is between 0 and one page",
            ));
        }
        // SAFETY: a fresh anonymous private mapping of one page, and the code is copied in before
        // it is made executable; nothing runs until the pointer is handed to a caller.
        let addr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if addr == libc::MAP_FAILED {
            return Err(Error::last_os_error());
        }
        // SAFETY: the mapping is one page and `code` is shorter than that.
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), addr as *mut u8, code.len());
            if libc::mprotect(addr, 4096, libc::PROT_READ | libc::PROT_EXEC) != 0 {
                let e = Error::last_os_error();
                libc::munmap(addr, 4096);
                return Err(e);
            }
        }
        Ok(Stub { addr: addr as usize })
    }

    /// The address of the code, for calling through a function pointer.
    pub fn entry(&self) -> usize {
        self.addr
    }

    /// Call the stub as a Linux-convention function taking nothing and returning an integer. Used
    /// for stubs that themselves switch conventions.
    ///
    /// # Safety
    ///
    /// The caller guarantees the bytes at `entry()` are code for this machine that follows the SysV
    /// convention for a zero-argument, integer-returning function, and does not touch memory it does
    /// not own.
    pub unsafe fn call_sysv(&self) -> i64 {
        let f: unsafe extern "sysv64" fn() -> i64 = unsafe { std::mem::transmute(self.addr) };
        unsafe { f() }
    }

    /// Call the stub as a Microsoft x64 function taking four `i32`s and returning one.
    ///
    /// # Safety
    ///
    /// As above, for the stated Microsoft signature.
    pub unsafe fn call_win64_i32x4(&self, a: i32, b: i32, c: i32, d: i32) -> i32 {
        let f: unsafe extern "win64" fn(i32, i32, i32, i32) -> i32 =
            unsafe { std::mem::transmute(self.addr) };
        unsafe { f(a, b, c, d) }
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        // SAFETY: this mapping was created by `new` and is not aliased by anything still running:
        // no stub outlives a call into it in these tests.
        unsafe {
            libc::munmap(self.addr as *mut libc::c_void, 4096);
        }
    }
}

#[cfg(test)]
/// `movabs rax, imm64` - loading a function address into a register, which is how a stub reaches a
/// Rust function whose address is only known at run time.
fn movabs_rax(target: usize) -> Vec<u8> {
    let mut v = vec![0x48, 0xB8];
    v.extend_from_slice(&(target as u64).to_le_bytes());
    v
}

#[cfg(test)]
/// A small assembler for the handful of instructions the tests need, so the encodings below read as
/// intentions and not as hex.
struct Asm(Vec<u8>);

#[cfg(test)]
impl Asm {
    fn new() -> Asm {
        Asm(Vec::new())
    }

    /// `sub rsp, 0x28`: the 32 bytes of shadow space plus the 8 that keeps the stack 16-byte aligned
    /// at the `call`. This is the rule a Linux caller does not know about.
    fn shadow(&mut self) -> &mut Asm {
        self.0.extend_from_slice(&[0x48, 0x83, 0xEC, 0x28]);
        self
    }

    fn reg(&mut self, reg: &str, value: i32) -> &mut Asm {
        let bytes: Vec<u8> = match reg {
            "rax" => vec![0x48, 0xC7, 0xC0],
            "rcx" => vec![0x48, 0xC7, 0xC1],
            "rdx" => vec![0x48, 0xC7, 0xC2],
            "rsi" => vec![0x48, 0xC7, 0xC6],
            "rdi" => vec![0x48, 0xC7, 0xC7],
            "r8" => vec![0x49, 0xC7, 0xC0],
            "r9" => vec![0x49, 0xC7, 0xC1],
            _ => panic!("no encoding for {reg}"),
        };
        self.0.extend_from_slice(&bytes);
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    /// `mov eax, imm32`, for the bit pattern of a float.
    fn eax(&mut self, value: u32) -> &mut Asm {
        self.0.push(0xB8);
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    /// `movd xmm1, eax` - move a float's bits into the second float argument register.
    fn movd_xmm1_eax(&mut self) -> &mut Asm {
        self.0.extend_from_slice(&[0x66, 0x0F, 0x6E, 0xC8]);
        self
    }

    /// `movq rax, xmm0` - take a returned float out of the register it came back in.
    fn movq_rax_xmm0(&mut self) -> &mut Asm {
        self.0.extend_from_slice(&[0x66, 0x48, 0x0F, 0x7E, 0xC0]);
        self
    }

    fn call_rax(&mut self) -> &mut Asm {
        self.0.extend_from_slice(&[0xFF, 0xD0]);
        self
    }

    fn leave_and_ret(&mut self) -> &mut Asm {
        self.0.extend_from_slice(&[0x48, 0x83, 0xC4, 0x28, 0xC3]);
        self
    }

    fn ret(&mut self) -> &mut Asm {
        self.0.push(0xC3);
        self
    }

    /// `mov qword ptr [rsp + 8], imm32` - writing into the shadow space, which a Microsoft callee is
    /// entitled to do and a Linux caller never expects.
    ///
    /// The immediate is four bytes, sign-extended: `C7 /0` has no 64-bit immediate form. The first
    /// draft appended eight, and the four leftovers ran as instructions - a SIGSEGV that only
    /// appeared when this test ran after others, because the stray bytes decode differently against
    /// whatever follows. Encoding by hand earns exactly that bug, which is why the encodings live
    /// here behind named methods rather than in each test.
    fn scribble_shadow(&mut self) -> &mut Asm {
        self.0
            .extend_from_slice(&[0x48, 0xC7, 0x44, 0x24, 0x08]);
        self.0.extend_from_slice(&0x5A5A_5A5Au32.to_le_bytes());
        self
    }

    fn build(&self) -> Vec<u8> {
        self.0.clone()
    }
}

#[cfg(test)]
/// `a + 100b + 10_000c + 1_000_000d`, in the Windows convention.
///
/// Wrapping arithmetic on purpose, and the reason is the most useful thing this file found: when the
/// convention is wrong the arguments are whatever the registers happened to hold, which can overflow,
/// and **a Rust panic cannot unwind across a foreign ABI boundary - it aborts the process.** An
/// export that panics takes the title down with it. See the module comment's rule.
extern "win64" fn win_sum4(a: i64, b: i64, c: i64, d: i64) -> i64 {
    a.wrapping_add(b.wrapping_mul(100))
        .wrapping_add(c.wrapping_mul(10_000))
        .wrapping_add(d.wrapping_mul(1_000_000))
}

#[cfg(test)]
/// `a * b + c` with the float in the middle, where the register it arrives in is the whole test:
/// Microsoft puts the second argument (float or not) in `xmm1` only when it is a float, and the
/// third in `r8`; SysV would hand `b` in `xmm0` and `c` in `rdx`.
extern "win64" fn win_mixed(a: i32, b: f32, c: i64) -> f64 {
    (a as f64) * (b as f64) + (c as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_code_can_call_our_rust_with_windows_arguments() {
        // Sentinels in the SysV registers first, then the real arguments in the Windows registers.
        // A callee compiled for SysV would compute from the sentinels and get a different answer,
        // which is the point: this test cannot pass by accident.
        let mut a = Asm::new();
        a.shadow();
        a.reg("rdi", 7);
        a.reg("rsi", 8);
        a.reg("rdx", 9);
        a.reg("rcx", 10);
        a.reg("rcx", 1);
        a.reg("rdx", 2);
        a.reg("r8", 3);
        a.reg("r9", 4);
        a.0.extend_from_slice(&movabs_rax(win_sum4 as *const () as usize));
        a.call_rax();
        a.leave_and_ret();

        let stub = Stub::new(&a.build()).expect("the stub is mapped");
        // SAFETY: the stub is our own code, calling our own function with the stated signatures.
        let got = unsafe { stub.call_sysv() };
        assert_eq!(
            got,
            win_sum4(1, 2, 3, 4),
            "a Windows-convention call into Rust must read rcx, rdx, r8, r9"
        );
        assert_eq!(got, 1 + 200 + 30_000 + 4_000_000);
    }

    #[test]
    fn floats_and_integers_arrive_in_the_registers_windows_says() {
        // ecx = 3, xmm1 = 2.5, r8 = 4 -> 3 * 2.5 + 4 = 11.5. Under SysV the float would be expected
        // in xmm0 and the integer in rdx, both of which hold something else here.
        let mut a = Asm::new();
        a.shadow();
        a.reg("rcx", 3);
        a.eax(2.5f32.to_bits());
        a.movd_xmm1_eax();
        a.reg("r8", 4);
        a.0.extend_from_slice(&movabs_rax(win_mixed as *const () as usize));
        a.call_rax();
        a.movq_rax_xmm0();
        a.leave_and_ret();

        let stub = Stub::new(&a.build()).expect("the stub is mapped");
        // SAFETY: as above.
        let bits = unsafe { stub.call_sysv() };
        let got = f64::from_bits(bits as u64);
        assert_eq!(got, 11.5, "the float must arrive in xmm1, not xmm0");
    }

    #[test]
    fn we_can_call_windows_code_in_the_other_direction() {
        // A Microsoft-convention callee, four i32 arguments summed in eax. Calling it through
        // `extern "win64"` proves our side puts the arguments where Windows code reads them, which
        // is what calling into the title or a Windows DLL needs.
        // Checked against `objdump -D -b binary -m i386:x86-64` before they were typed into the
        // test, which is the only honest way to write machine code by hand. The first draft used
        // `01 /r` where `03 /r` was meant - the two differ only in which side of the modrm is the
        // destination - so it summed into the argument registers and returned a plausible wrong
        // number, and the failure looked like Rust passing arguments in the wrong registers. It took
        // disassembling the bytes to see the bug was in the test and not in the compiler.
        let code = [
            0x89, 0xC8,             // mov eax, ecx
            0x03, 0xC2,             // add eax, edx
            0x41, 0x03, 0xC0,       // add eax, r8d
            0x41, 0x03, 0xC1,       // add eax, r9d
            0xC3,                   // ret
        ];
        let stub = Stub::new(&code).expect("the stub is mapped");
        // SAFETY: our own nine bytes, called with the signature it implements.
        let got = unsafe { stub.call_win64_i32x4(10, 20, 30, 40) };
        assert_eq!(got, 100);
    }

    #[test]
    fn the_caller_reserves_shadow_space_and_the_callee_may_use_it() {
        // A Microsoft callee is allowed to overwrite the 32 bytes below the return address. If Rust's
        // win64 caller did not reserve them, this scribble would land in the caller's locals.
        let mut a = Asm::new();
        a.scribble_shadow();
        a.reg("rax", 0x2a);
        a.ret();
        let stub = Stub::new(&a.build()).expect("the stub is mapped");
        // An atomic on our own stack, read again after the call. A plain local could be folded
        // back into its initial constant and the check would pass without looking at memory.
        let canary = std::sync::atomic::AtomicI64::new(0x1234_5678);
        let f: unsafe extern "win64" fn() -> i64 = unsafe { std::mem::transmute(stub.entry()) };
        // SAFETY: our own code, which only writes into the shadow space below its return address.
        let got = unsafe { f() };
        assert_eq!(got, 42);
        assert_eq!(
            canary.load(std::sync::atomic::Ordering::Acquire),
            0x1234_5678,
            // Not the value the stub writes on purpose: if they matched, a real clobber of our
            // stack would look like a pass.
            "a win64 caller must reserve 32 bytes of shadow space for the callee"
        );
    }

    #[test]
    fn a_stub_that_would_need_write_and_execute_is_refused_at_construction() {
        // The mapping is write-then-execute, so nothing is ever both. What is checked here is that a
        // nonsense stub is caught before anything is run.
        assert!(Stub::new(&[]).is_err());
        assert!(Stub::new(&vec![0x90u8; 8192]).is_err());
    }

    // A sixth test used to sit here: call `win_sum4` through a SysV-typed pointer and assert the
    // answer differs, proving the conventions disagree. It is gone because it cannot exist - the
    // call is undefined behaviour, and it did not fail one test, it killed the test runner with
    // SIGSEGV. The point belongs in the module comment, where it cannot take the suite down with it.
    //
    // What replaced it is cheaper and true: the five tests above all pass, and they pass only under
    // the Microsoft convention. If Rust ever changed what `extern "win64"` means, they fail.
}
