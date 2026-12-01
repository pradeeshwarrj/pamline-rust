//! BirdNET models through the TensorFlow Lite C library (`tensorflowlite_c`),
//! loaded at run time. One `Model` is shared; every worker thread has its own
//! `Interpreter` (one thread, one segment at a time, as birdnet's workers do).
//! See `spikes/birdnet/REPORT.md` for why the C library and how it is built.

use libloading::Library;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[repr(C)]
struct Opaque {
    _p: [u8; 0],
}

type Status = c_int; // kTfLiteOk = 0

/// The C functions the engine uses.
#[derive(Clone, Copy)]
struct Api {
    model_create: unsafe extern "C" fn(*const c_char) -> *mut Opaque,
    model_delete: unsafe extern "C" fn(*mut Opaque),
    options_create: unsafe extern "C" fn() -> *mut Opaque,
    options_delete: unsafe extern "C" fn(*mut Opaque),
    options_threads: unsafe extern "C" fn(*mut Opaque, i32),
    interp_create: unsafe extern "C" fn(*const Opaque, *const Opaque) -> *mut Opaque,
    interp_delete: unsafe extern "C" fn(*mut Opaque),
    resize_input: unsafe extern "C" fn(*mut Opaque, i32, *const c_int, i32) -> Status,
    allocate: unsafe extern "C" fn(*mut Opaque) -> Status,
    input: unsafe extern "C" fn(*const Opaque, i32) -> *mut Opaque,
    output: unsafe extern "C" fn(*const Opaque, i32) -> *const Opaque,
    invoke: unsafe extern "C" fn(*mut Opaque) -> Status,
    copy_from: unsafe extern "C" fn(*mut Opaque, *const c_void, usize) -> Status,
    copy_to: unsafe extern "C" fn(*const Opaque, *mut c_void, usize) -> Status,
    byte_size: unsafe extern "C" fn(*const Opaque) -> usize,
    version: unsafe extern "C" fn() -> *const c_char,
}

#[cfg(windows)]
const LIB_NAME: &str = "tensorflowlite_c.dll";
#[cfg(target_os = "macos")]
const LIB_NAME: &str = "libtensorflowlite_c.dylib";
#[cfg(all(unix, not(target_os = "macos")))]
const LIB_NAME: &str = "libtensorflowlite_c.so";

/// The folder of `vendor/tflite` with this platform's build.
const VENDOR_DIR: &str = if cfg!(all(windows, target_arch = "x86_64")) {
    "windows-x64"
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    "macos-arm64"
} else if cfg!(target_os = "macos") {
    "macos-x64"
} else {
    "linux-x64"
};

/// Where the library may be: `PAMFLOW_TFLITE` (the file or its folder), next to the
/// engine (the installed app puts it there), its `lib` folder, then, for an engine
/// built in this repository (`target/<profile>/`), `vendor/tflite/<platform>/`.
pub fn candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(p) = std::env::var("PAMFLOW_TFLITE") {
        let p = PathBuf::from(p);
        out.push(if p.is_dir() { p.join(LIB_NAME) } else { p });
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        out.push(dir.join(LIB_NAME));
        out.push(dir.join("lib").join(LIB_NAME));
        // target/<profile>/pamflow-engine(.exe) in this repository
        if let Some(repo) = dir.parent().and_then(Path::parent) {
            out.push(repo.join("vendor/tflite").join(VENDOR_DIR).join(LIB_NAME));
        }
    }
    out
}

static API: OnceLock<Result<(Api, String), String>> = OnceLock::new();

fn api() -> Result<&'static Api, String> {
    API.get_or_init(|| {
        let path = candidates()
            .into_iter()
            .find(|p| p.is_file())
            .ok_or_else(|| {
                format!(
                    "The TensorFlow Lite library ({LIB_NAME}) was not found next to the engine (or in PAMFLOW_TFLITE); BirdNET cannot run without it."
                )
            })?;
        let lib = unsafe { Library::new(&path) }.map_err(|e| format!("Could not load {}: {e}", path.display()))?;
        let lib: &'static Library = Box::leak(Box::new(lib));
        macro_rules! sym {
            ($name:literal) => {
                *unsafe { lib.get($name) }.map_err(|e| format!("{}: {e}", String::from_utf8_lossy($name)))?
            };
        }
        let api = Api {
            model_create: sym!(b"TfLiteModelCreateFromFile"),
            model_delete: sym!(b"TfLiteModelDelete"),
            options_create: sym!(b"TfLiteInterpreterOptionsCreate"),
            options_delete: sym!(b"TfLiteInterpreterOptionsDelete"),
            options_threads: sym!(b"TfLiteInterpreterOptionsSetNumThreads"),
            interp_create: sym!(b"TfLiteInterpreterCreate"),
            interp_delete: sym!(b"TfLiteInterpreterDelete"),
            resize_input: sym!(b"TfLiteInterpreterResizeInputTensor"),
            allocate: sym!(b"TfLiteInterpreterAllocateTensors"),
            input: sym!(b"TfLiteInterpreterGetInputTensor"),
            output: sym!(b"TfLiteInterpreterGetOutputTensor"),
            invoke: sym!(b"TfLiteInterpreterInvoke"),
            copy_from: sym!(b"TfLiteTensorCopyFromBuffer"),
            copy_to: sym!(b"TfLiteTensorCopyToBuffer"),
            byte_size: sym!(b"TfLiteTensorByteSize"),
            version: sym!(b"TfLiteVersion"),
        };
        let version = unsafe { CStr::from_ptr((api.version)()) }.to_string_lossy().into_owned();
        Ok((api, version))
    })
    .as_ref()
    .map(|(a, _)| a)
    .map_err(Clone::clone)
}

/// The library's version ("2.19.0" for the 2.21 build, see the spike report).
pub fn version() -> Result<String, String> {
    api()?;
    Ok(API.get().and_then(|r| r.as_ref().ok()).map(|(_, v)| v.clone()).unwrap_or_default())
}

/// A loaded `.tflite` model (shared by the interpreters).
pub struct Model {
    ptr: *mut Opaque,
    api: &'static Api,
}

// the C API allows one model to be used by several interpreters at once
unsafe impl Send for Model {}
unsafe impl Sync for Model {}

impl Model {
    pub fn load(path: &Path) -> Result<Model, String> {
        let api = api()?;
        let c = CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        let ptr = unsafe { (api.model_create)(c.as_ptr()) };
        if ptr.is_null() {
            return Err(format!("The model could not be loaded: {}", path.display()));
        }
        Ok(Model { ptr, api })
    }

    pub fn interpreter(&self) -> Result<Interpreter<'_>, String> {
        let api = self.api;
        unsafe {
            let opts = (api.options_create)();
            (api.options_threads)(opts, 1);
            let ptr = (api.interp_create)(self.ptr, opts);
            (api.options_delete)(opts);
            if ptr.is_null() {
                return Err("The model's interpreter could not be created.".into());
            }
            let mut it = Interpreter { ptr, api, _model: self, n_out: 0 };
            let dims = [1 as c_int, SEGMENT as c_int];
            if (api.resize_input)(ptr, 0, dims.as_ptr(), 2) != 0 || (api.allocate)(ptr) != 0 {
                return Err(format!("The model does not take {SEGMENT} samples (3 s at 48 kHz)."));
            }
            it.n_out = (api.byte_size)((api.output)(ptr, 0)) / 4;
            Ok(it)
        }
    }
}

impl Drop for Model {
    fn drop(&mut self) {
        unsafe { (self.api.model_delete)(self.ptr) }
    }
}

/// Samples in one model input: 3 s at 48 kHz.
pub const SEGMENT: usize = 144_000;

// an interpreter is used by one thread at a time
unsafe impl Send for Interpreter<'_> {}

/// One interpreter, used by one thread.
pub struct Interpreter<'m> {
    ptr: *mut Opaque,
    api: &'static Api,
    _model: &'m Model,
    n_out: usize,
}

impl Interpreter<'_> {
    /// Number of model outputs (species).
    pub fn n_outputs(&self) -> usize {
        self.n_out
    }

    /// The logits for one segment of `SEGMENT` samples.
    pub fn run(&mut self, segment: &[f32], out: &mut Vec<f32>) -> Result<(), String> {
        assert_eq!(segment.len(), SEGMENT);
        let api = self.api;
        unsafe {
            let input = (api.input)(self.ptr, 0);
            if (api.copy_from)(input, segment.as_ptr().cast(), SEGMENT * 4) != 0 {
                return Err("could not pass the audio to the model".into());
            }
            if (api.invoke)(self.ptr) != 0 {
                return Err("the model failed on a segment".into());
            }
            out.resize(self.n_out, 0.0);
            if (api.copy_to)((api.output)(self.ptr, 0), out.as_mut_ptr().cast(), self.n_out * 4) != 0 {
                return Err("could not read the model's output".into());
            }
        }
        Ok(())
    }
}

impl Drop for Interpreter<'_> {
    fn drop(&mut self) {
        unsafe { (self.api.interp_delete)(self.ptr) }
    }
}
