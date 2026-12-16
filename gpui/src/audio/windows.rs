use super::*;

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const CLSID_MM_DEVICE_ENUMERATOR: Guid = Guid {
    data1: 0xBCDE0395,
    data2: 0xE52F,
    data3: 0x467C,
    data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
};
const IID_IMM_DEVICE_ENUMERATOR: Guid = Guid {
    data1: 0xA95664D2,
    data2: 0x9614,
    data3: 0x4F35,
    data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
};
const IID_IAUDIO_CLIENT: Guid = Guid {
    data1: 0x1CB9AD4C,
    data2: 0xDBFA,
    data3: 0x4C32,
    data4: [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
};
const IID_IAUDIO_CAPTURE_CLIENT: Guid = Guid {
    data1: 0xC8ADBD64,
    data2: 0xE71E,
    data3: 0x48A0,
    data4: [0xA4, 0xDE, 0x18, 0x5C, 0x39, 0x5C, 0xD3, 0x17],
};

#[repr(C, packed)]
struct WaveFormatEx {
    format_tag: u16,
    channels: u16,
    samples_per_sec: u32,
    avg_bytes_per_sec: u32,
    block_align: u16,
    bits_per_sample: u16,
    cb_size: u16,
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(
        rclsid: *const Guid,
        outer: *mut c_void,
        clsctx: u32,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> i32;
}

unsafe fn vtable(obj: *mut c_void) -> *const *const c_void {
    unsafe { *(obj as *const *const *const c_void) }
}

unsafe fn release(obj: *mut c_void) {
    if !obj.is_null() {
        let f: unsafe extern "system" fn(*mut c_void) -> u32 =
            unsafe { std::mem::transmute(*vtable(obj).add(2)) };
        unsafe { f(obj) };
    }
}

pub fn capture_source(shared: Arc<SharedCapture>, source: i32) {
    unsafe {
        let hr = CoInitializeEx(std::ptr::null_mut(), 0);
        if hr != 0 && hr != 1 {
            shared.fail(source, "ComInitFailed");
            return;
        }
        let result = capture_wasapi(&shared, source);
        CoUninitialize();
        if let Err(code) = result {
            shared.fail(source, code);
        }
    }
}

unsafe fn capture_wasapi(shared: &SharedCapture, source: i32) -> Result<(), &'static str> {
    let mut enumerator: *mut c_void = std::ptr::null_mut();
    let hr = unsafe {
        CoCreateInstance(
            &CLSID_MM_DEVICE_ENUMERATOR,
            std::ptr::null_mut(),
            23, // CLSCTX_ALL
            &IID_IMM_DEVICE_ENUMERATOR,
            &mut enumerator,
        )
    };
    if hr < 0 || enumerator.is_null() {
        return Err("WasapiEnumeratorFailed");
    }

    let mut device: *mut c_void = std::ptr::null_mut();
    let get_default: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32 =
        unsafe { std::mem::transmute(*vtable(enumerator).add(4)) };
    let data_flow = if source == 0 { 1 } else { 0 }; // 1 = eCapture, 0 = eRender (loopback)
    let hr = unsafe { get_default(enumerator, data_flow, 0, &mut device) };
    unsafe { release(enumerator) };
    if hr < 0 || device.is_null() {
        return Err("WasapiEndpointUnavailable");
    }

    let mut client: *mut c_void = std::ptr::null_mut();
    let activate: unsafe extern "system" fn(
        *mut c_void,
        *const Guid,
        u32,
        *mut c_void,
        *mut *mut c_void,
    ) -> i32 = unsafe { std::mem::transmute(*vtable(device).add(3)) };
    let hr = unsafe {
        activate(
            device,
            &IID_IAUDIO_CLIENT,
            23,
            std::ptr::null_mut(),
            &mut client,
        )
    };
    unsafe { release(device) };
    if hr < 0 || client.is_null() {
        return Err("WasapiActivateFailed");
    }

    let format = WaveFormatEx {
        format_tag: 3, // WAVE_FORMAT_IEEE_FLOAT
        channels: 1,
        samples_per_sec: SAMPLE_RATE as u32,
        avg_bytes_per_sec: (SAMPLE_RATE * 4) as u32,
        block_align: 4,
        bits_per_sample: 32,
        cb_size: 0,
    };
    // AUTOCONVERTPCM | SRC_DEFAULT_QUALITY (+ LOOPBACK for render capture)
    let mut flags: u32 = 0x8000_0000 | 0x0800_0000;
    if source == 1 {
        flags |= 0x0002_0000;
    }
    let initialize: unsafe extern "system" fn(
        *mut c_void,
        u32,
        u32,
        i64,
        i64,
        *const WaveFormatEx,
        *const Guid,
    ) -> i32 = unsafe { std::mem::transmute(*vtable(client).add(3)) };
    let hr = unsafe { initialize(client, 0, flags, 1_000_000, 0, &format, std::ptr::null()) };
    if hr < 0 {
        unsafe { release(client) };
        return Err("WasapiInitializeFailed");
    }

    let mut capture: *mut c_void = std::ptr::null_mut();
    let get_service: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32 =
        unsafe { std::mem::transmute(*vtable(client).add(14)) };
    let hr = unsafe { get_service(client, &IID_IAUDIO_CAPTURE_CLIENT, &mut capture) };
    if hr < 0 || capture.is_null() {
        unsafe { release(client) };
        return Err("WasapiCaptureServiceFailed");
    }

    let start_fn: unsafe extern "system" fn(*mut c_void) -> i32 =
        unsafe { std::mem::transmute(*vtable(client).add(10)) };
    let stop_fn: unsafe extern "system" fn(*mut c_void) -> i32 =
        unsafe { std::mem::transmute(*vtable(client).add(11)) };
    let get_next_packet: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32 =
        unsafe { std::mem::transmute(*vtable(capture).add(5)) };
    let get_buffer: unsafe extern "system" fn(
        *mut c_void,
        *mut *const u8,
        *mut u32,
        *mut u32,
        *mut u64,
        *mut u64,
    ) -> i32 = unsafe { std::mem::transmute(*vtable(capture).add(3)) };
    let release_buffer: unsafe extern "system" fn(*mut c_void, u32) -> i32 =
        unsafe { std::mem::transmute(*vtable(capture).add(4)) };

    if unsafe { start_fn(client) } < 0 {
        unsafe {
            release(capture);
            release(client);
        }
        return Err("WasapiStartFailed");
    }

    let mut scratch = Vec::with_capacity(FRAME_SAMPLES * 4);
    while !shared.stopped.load(Ordering::Relaxed) {
        let mut packet_frames: u32 = 0;
        if unsafe { get_next_packet(capture, &mut packet_frames) } < 0 {
            unsafe {
                stop_fn(client);
                release(capture);
                release(client);
            }
            return Err("WasapiPacketError");
        }
        if packet_frames == 0 {
            // Loopback outputs no packets during silence; keep watchdog alive.
            shared.mark_alive(source, 1);
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        while packet_frames > 0 && !shared.stopped.load(Ordering::Relaxed) {
            let mut data_ptr: *const u8 = std::ptr::null();
            let mut num_frames: u32 = 0;
            let mut buf_flags: u32 = 0;
            let hr = unsafe {
                get_buffer(
                    capture,
                    &mut data_ptr,
                    &mut num_frames,
                    &mut buf_flags,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if hr < 0 {
                unsafe {
                    stop_fn(client);
                    release(capture);
                    release(client);
                }
                return Err("WasapiGetBufferError");
            }
            if num_frames > 0 {
                scratch.clear();
                if (buf_flags & 0x2) != 0 || data_ptr.is_null() {
                    scratch.resize(num_frames as usize, 0.0);
                } else {
                    let slice = unsafe {
                        std::slice::from_raw_parts(data_ptr as *const f32, num_frames as usize)
                    };
                    scratch.extend_from_slice(slice);
                }
                shared.record_block(source, &scratch, 1);
            }
            let _ = unsafe { release_buffer(capture, num_frames) };
            packet_frames = 0;
            if unsafe { get_next_packet(capture, &mut packet_frames) } < 0 {
                break;
            }
        }
    }

    unsafe {
        stop_fn(client);
        release(capture);
        release(client);
    }
    Ok(())
}
