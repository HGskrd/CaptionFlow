use super::*;
use std::ffi::CString;

#[repr(C)]
struct PaSampleSpec {
    format: i32,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct PaBufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

type FnPaSimpleNew = unsafe extern "C" fn(
    *const std::ffi::c_char,
    *const std::ffi::c_char,
    i32,
    *const std::ffi::c_char,
    *const std::ffi::c_char,
    *const PaSampleSpec,
    *const c_void,
    *const PaBufferAttr,
    *mut i32,
) -> *mut c_void;
type FnPaSimpleRead = unsafe extern "C" fn(*mut c_void, *mut c_void, usize, *mut i32) -> i32;
type FnPaSimpleFree = unsafe extern "C" fn(*mut c_void);

pub fn capture_source(shared: Arc<SharedCapture>, source: i32) {
    let lib = unsafe {
        Library::new("libpulse-simple.so.0").or_else(|_| Library::new("libpulse-simple.so"))
    };
    let Ok(lib) = lib else {
        shared.fail(source, "PulseSimpleMissing");
        return;
    };
    let (pa_new, pa_read, pa_free) = unsafe {
        let Ok(a) = lib.get::<FnPaSimpleNew>(b"pa_simple_new\0") else {
            shared.fail(source, "PulseSymbolMissing");
            return;
        };
        let Ok(b) = lib.get::<FnPaSimpleRead>(b"pa_simple_read\0") else {
            shared.fail(source, "PulseSymbolMissing");
            return;
        };
        let Ok(c) = lib.get::<FnPaSimpleFree>(b"pa_simple_free\0") else {
            shared.fail(source, "PulseSymbolMissing");
            return;
        };
        (*a, *b, *c)
    };

    let app_name = CString::new("CaptionFlow").unwrap();
    let stream_name = CString::new(if source == 0 {
        "Microphone"
    } else {
        "System audio"
    })
    .unwrap();
    let dev_name = CString::new(if source == 0 {
        "@DEFAULT_SOURCE@"
    } else {
        "@DEFAULT_MONITOR@"
    })
    .unwrap();

    let spec = PaSampleSpec {
        format: 5, // PA_SAMPLE_FLOAT32LE
        rate: SAMPLE_RATE as u32,
        channels: 1,
    };
    let frag_bytes = (FRAME_SAMPLES * 2 * 4) as u32; // 20 ms
    let attr = PaBufferAttr {
        maxlength: u32::MAX,
        tlength: u32::MAX,
        prebuf: u32::MAX,
        minreq: u32::MAX,
        fragsize: frag_bytes,
    };
    let mut err: i32 = 0;
    let handle = unsafe {
        pa_new(
            std::ptr::null(),
            app_name.as_ptr(),
            2, // PA_STREAM_RECORD
            dev_name.as_ptr(),
            stream_name.as_ptr(),
            &spec,
            std::ptr::null(),
            &attr,
            &mut err,
        )
    };
    if handle.is_null() {
        shared.fail(source, "PulseOpenFailed");
        return;
    }

    let mut samples = vec![0.0f32; FRAME_SAMPLES * 2];
    while !shared.stopped.load(Ordering::Relaxed) {
        let rc = unsafe {
            pa_read(
                handle,
                samples.as_mut_ptr().cast(),
                samples.len() * 4,
                &mut err,
            )
        };
        if rc < 0 {
            shared.fail(source, "PulseReadFailed");
            break;
        }
        shared.record_block(source, &samples, 1);
    }
    unsafe { pa_free(handle) };
}
