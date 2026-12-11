//! Standard floating-point functions backed by libm.

#![allow(clippy::missing_safety_doc, non_camel_case_types)]

use core::ffi::c_int;
use saeos_c_api_macros::c_api;

use crate::c_types::{
    FE_ALL_EXCEPT, FE_DOWNWARD, FE_TONEAREST, FE_TOWARDZERO, FE_UPWARD, fexcept_t,
};

fn mxcsr() -> u32 {
    let mut word = 0u32;
    unsafe {
        core::arch::asm!("stmxcsr [{}]", in(reg) &mut word, options(nostack, preserves_flags))
    };
    word
}

fn set_mxcsr(word: u32) {
    unsafe {
        core::arch::asm!("ldmxcsr [{}]", in(reg) &word, options(nostack, readonly, preserves_flags))
    };
}

#[c_api(header = "fenv.h")]
pub extern "C" fn fetestexcept(mask: c_int) -> c_int {
    let status: u16;
    unsafe { core::arch::asm!("fnstsw ax", out("ax") status, options(nostack, preserves_flags)) };
    (mxcsr() as c_int | c_int::from(status)) & mask & FE_ALL_EXCEPT
}

#[c_api(header = "fenv.h")]
pub unsafe extern "C" fn fegetexceptflag(output: *mut fexcept_t, mask: c_int) -> c_int {
    unsafe { output.write(fetestexcept(mask) as fexcept_t) };
    0
}

#[c_api(header = "fenv.h")]
pub unsafe extern "C" fn fesetexceptflag(input: *const fexcept_t, mask: c_int) -> c_int {
    let mask = (mask & FE_ALL_EXCEPT) as u32;
    // FNSTENV saves the 32-bit-mode x87 environment (also used in long mode)
    // and temporarily masks exceptions until FLDENV restores it.
    let mut environment = [0u32; 7];
    let flags = unsafe { input.read() };
    unsafe {
        core::arch::asm!("fnstenv [{}]", in(reg) environment.as_mut_ptr(), options(nostack, preserves_flags));
        environment[1] &= !mask;
        core::arch::asm!("fldenv [{}]", in(reg) environment.as_ptr(), options(nostack, readonly, preserves_flags));
    }
    set_mxcsr((mxcsr() & !mask) | (flags & mask));
    0
}

#[c_api(header = "fenv.h")]
pub extern "C" fn feclearexcept(mask: c_int) -> c_int {
    unsafe { fesetexceptflag(&0, mask) }
}

#[c_api(header = "fenv.h")]
pub extern "C" fn feraiseexcept(mask: c_int) -> c_int {
    let mask = (mask & FE_ALL_EXCEPT) as u32;
    set_mxcsr(mxcsr() | mask);
    0
}

#[c_api(header = "fenv.h")]
pub extern "C" fn fegetround() -> c_int {
    let mut control = 0u32;
    unsafe {
        core::arch::asm!("stmxcsr [{}]", in(reg) &mut control, options(nostack, preserves_flags))
    };
    (control as c_int >> 3) & FE_TOWARDZERO
}

#[c_api(header = "fenv.h")]
pub extern "C" fn fesetround(mode: c_int) -> c_int {
    if !matches!(mode, FE_TONEAREST | FE_DOWNWARD | FE_UPWARD | FE_TOWARDZERO) {
        return -1;
    }
    let mut sse = 0u32;
    let mut x87 = 0u16;
    unsafe {
        core::arch::asm!("stmxcsr [{}]", in(reg) &mut sse, options(nostack, preserves_flags));
        core::arch::asm!("fnstcw [{}]", in(reg) &mut x87, options(nostack, preserves_flags));
        sse = (sse & !(0xc00 << 3)) | ((mode as u32) << 3);
        x87 = (x87 & !0xc00) | mode as u16;
        core::arch::asm!("ldmxcsr [{}]", in(reg) &sse, options(nostack, readonly, preserves_flags));
        core::arch::asm!("fldcw [{}]", in(reg) &x87, options(nostack, readonly, preserves_flags));
    }
    0
}

#[c_api(header = "math.h")]
pub extern "C" fn acos(x: f64) -> f64 {
    libm::acos(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn asin(x: f64) -> f64 {
    libm::asin(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn atan(x: f64) -> f64 {
    libm::atan(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn ceil(x: f64) -> f64 {
    libm::ceil(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn cos(x: f64) -> f64 {
    libm::cos(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn cosh(x: f64) -> f64 {
    libm::cosh(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn exp(x: f64) -> f64 {
    libm::exp(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn exp2(x: f64) -> f64 {
    libm::exp2(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn expm1(x: f64) -> f64 {
    libm::expm1(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn fabs(x: f64) -> f64 {
    libm::fabs(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn floor(x: f64) -> f64 {
    libm::floor(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn log(x: f64) -> f64 {
    libm::log(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn log10(x: f64) -> f64 {
    libm::log10(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn log1p(x: f64) -> f64 {
    libm::log1p(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn log2(x: f64) -> f64 {
    libm::log2(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn logb(x: f64) -> f64 {
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return f64::INFINITY;
    }
    if x.is_nan() {
        return x;
    }
    libm::ilogb(x) as f64
}

#[c_api(header = "math.h")]
pub extern "C" fn logbf(x: f32) -> f32 {
    if x == 0.0 {
        return f32::NEG_INFINITY;
    }
    if x.is_infinite() {
        return f32::INFINITY;
    }
    if x.is_nan() {
        return x;
    }
    libm::ilogbf(x) as f32
}

#[c_api(header = "math.h")]
pub extern "C" fn lround(x: f64) -> core::ffi::c_long {
    libm::round(x) as core::ffi::c_long
}

#[c_api(header = "math.h")]
pub extern "C" fn lroundf(x: f32) -> core::ffi::c_long {
    libm::roundf(x) as core::ffi::c_long
}

#[c_api(header = "math.h")]
pub extern "C" fn round(x: f64) -> f64 {
    libm::round(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn sin(x: f64) -> f64 {
    libm::sin(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn sinh(x: f64) -> f64 {
    libm::sinh(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn sqrt(x: f64) -> f64 {
    libm::sqrt(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn tan(x: f64) -> f64 {
    libm::tan(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn tanh(x: f64) -> f64 {
    libm::tanh(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn trunc(x: f64) -> f64 {
    libm::trunc(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn atan2(x: f64, y: f64) -> f64 {
    libm::atan2(x, y)
}

#[c_api(header = "math.h")]
pub extern "C" fn copysign(x: f64, y: f64) -> f64 {
    libm::copysign(x, y)
}

#[c_api(header = "math.h")]
pub extern "C" fn fdim(x: f64, y: f64) -> f64 {
    libm::fdim(x, y)
}

#[c_api(header = "math.h")]
pub extern "C" fn fmax(x: f64, y: f64) -> f64 {
    libm::fmax(x, y)
}

#[c_api(header = "math.h")]
pub extern "C" fn fmin(x: f64, y: f64) -> f64 {
    libm::fmin(x, y)
}

#[c_api(header = "math.h")]
pub extern "C" fn fmod(x: f64, y: f64) -> f64 {
    libm::fmod(x, y)
}

#[c_api(header = "math.h")]
pub extern "C" fn hypot(x: f64, y: f64) -> f64 {
    libm::hypot(x, y)
}

#[c_api(header = "math.h")]
pub extern "C" fn pow(x: f64, y: f64) -> f64 {
    libm::pow(x, y)
}

#[c_api(header = "math.h")]
pub extern "C" fn remainder(x: f64, y: f64) -> f64 {
    libm::remainder(x, y)
}

#[c_api(header = "math.h")]
pub unsafe extern "C" fn frexp(x: f64, output: *mut c_int) -> f64 {
    let (result, part) = libm::frexp(x);
    unsafe { output.write(part) };
    result
}

#[c_api(header = "math.h")]
pub unsafe extern "C" fn modf(x: f64, output: *mut f64) -> f64 {
    let (result, part) = libm::modf(x);
    unsafe { output.write(part) };
    result
}

#[c_api(header = "math.h")]
pub extern "C" fn ldexp(x: f64, exponent: c_int) -> f64 {
    libm::ldexp(x, exponent)
}

#[c_api(header = "math.h")]
pub extern "C" fn scalbn(x: f64, exponent: c_int) -> f64 {
    libm::scalbn(x, exponent)
}

#[c_api(header = "math.h")]
pub extern "C" fn acosf(x: f32) -> f32 {
    libm::acosf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn asinf(x: f32) -> f32 {
    libm::asinf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn atanf(x: f32) -> f32 {
    libm::atanf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn ceilf(x: f32) -> f32 {
    libm::ceilf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn cosf(x: f32) -> f32 {
    libm::cosf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn coshf(x: f32) -> f32 {
    libm::coshf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn expf(x: f32) -> f32 {
    libm::expf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn exp2f(x: f32) -> f32 {
    libm::exp2f(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn expm1f(x: f32) -> f32 {
    libm::expm1f(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn fabsf(x: f32) -> f32 {
    libm::fabsf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn floorf(x: f32) -> f32 {
    libm::floorf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn logf(x: f32) -> f32 {
    libm::logf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn log10f(x: f32) -> f32 {
    libm::log10f(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn log1pf(x: f32) -> f32 {
    libm::log1pf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn log2f(x: f32) -> f32 {
    libm::log2f(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn roundf(x: f32) -> f32 {
    libm::roundf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn sinf(x: f32) -> f32 {
    libm::sinf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn sinhf(x: f32) -> f32 {
    libm::sinhf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn sqrtf(x: f32) -> f32 {
    libm::sqrtf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn tanf(x: f32) -> f32 {
    libm::tanf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn tanhf(x: f32) -> f32 {
    libm::tanhf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn truncf(x: f32) -> f32 {
    libm::truncf(x)
}

#[c_api(header = "math.h")]
pub extern "C" fn atan2f(x: f32, y: f32) -> f32 {
    libm::atan2f(x, y)
}

#[c_api(header = "math.h")]
pub extern "C" fn copysignf(x: f32, y: f32) -> f32 {
    libm::copysignf(x, y)
}

#[c_api(header = "math.h")]
pub extern "C" fn fdimf(x: f32, y: f32) -> f32 {
    libm::fdimf(x, y)
}

#[c_api(header = "math.h")]
pub extern "C" fn fmaxf(x: f32, y: f32) -> f32 {
    libm::fmaxf(x, y)
}

#[c_api(header = "math.h")]
pub extern "C" fn fminf(x: f32, y: f32) -> f32 {
    libm::fminf(x, y)
}

#[c_api(header = "math.h")]
pub extern "C" fn fmodf(x: f32, y: f32) -> f32 {
    libm::fmodf(x, y)
}

#[c_api(header = "math.h")]
pub extern "C" fn hypotf(x: f32, y: f32) -> f32 {
    libm::hypotf(x, y)
}

#[c_api(header = "math.h")]
pub extern "C" fn powf(x: f32, y: f32) -> f32 {
    libm::powf(x, y)
}

#[c_api(header = "math.h")]
pub extern "C" fn remainderf(x: f32, y: f32) -> f32 {
    libm::remainderf(x, y)
}

#[c_api(header = "math.h")]
pub unsafe extern "C" fn frexpf(x: f32, output: *mut c_int) -> f32 {
    let (result, part) = libm::frexpf(x);
    unsafe { output.write(part) };
    result
}

#[c_api(header = "math.h")]
pub unsafe extern "C" fn modff(x: f32, output: *mut f32) -> f32 {
    let (result, part) = libm::modff(x);
    unsafe { output.write(part) };
    result
}

#[c_api(header = "math.h")]
pub extern "C" fn ldexpf(x: f32, exponent: c_int) -> f32 {
    libm::ldexpf(x, exponent)
}

#[c_api(header = "math.h")]
pub extern "C" fn scalbnf(x: f32, exponent: c_int) -> f32 {
    libm::scalbnf(x, exponent)
}
