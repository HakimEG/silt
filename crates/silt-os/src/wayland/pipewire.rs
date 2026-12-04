//! A screen cast's frames, read from the PipeWire remote a portal opened.
//! libpipewire is loaded with `dlopen` when a cast starts, as Chromium and
//! Firefox load it, rather than linked: `silt` is also the server's binary
//! and must run where PipeWire isn't installed. Only `pw_stream`'s consumer
//! side is used, with frames in shared memory, so nothing needs a GPU.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::fd::{IntoRawFd as _, OwnedFd};
use std::ptr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::pod::{self, VideoInfo};
use super::tiles::{Placement, Tile};

#[derive(Debug, Clone, thiserror::Error)]
pub enum PipeWireError {
    #[error("libpipewire-0.3 isn't installed here, so the screen can't be read: {0}")]
    Missing(String),
    #[error("PipeWire refused the screen cast: {0}")]
    Refused(&'static str),
    #[error("the screen cast failed: {0}")]
    Stream(String),
    #[error("the shared windows sent no picture within {0:?}")]
    NoFrames(Duration),
    #[error("the compositor sends this window only as GPU buffers, which Silt doesn't read")]
    GpuOnly,
}

const LIBRARY: &CStr = c"libpipewire-0.3.so.0";
const DIRECTION_INPUT: c_int = 0;
const FLAG_AUTOCONNECT: c_int = 1 << 0;
const FLAG_MAP_BUFFERS: c_int = 1 << 2;
const STATE_ERROR: c_int = -1;
const VERSION_STREAM_EVENTS: u32 = 2;

#[repr(C)]
struct SpaPod {
    size: u32,
    kind: u32,
}

#[repr(C)]
struct SpaChunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}

#[repr(C)]
struct SpaData {
    kind: u32,
    flags: u32,
    fd: i64,
    mapoffset: u32,
    maxsize: u32,
    data: *mut c_void,
    chunk: *mut SpaChunk,
}

#[repr(C)]
struct SpaMeta {
    kind: u32,
    size: u32,
    data: *mut c_void,
}

/// `struct spa_meta_region`.
#[repr(C)]
struct SpaRegion {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[repr(C)]
struct SpaBuffer {
    n_metas: u32,
    n_datas: u32,
    metas: *mut SpaMeta,
    datas: *mut SpaData,
}

/// `struct pw_buffer`'s leading field, the only one read.
#[repr(C)]
struct PwBuffer {
    buffer: *mut SpaBuffer,
}

/// `struct spa_hook`: a list link, callbacks, `removed` and `priv`.
#[repr(C)]
struct SpaHook([*mut c_void; 6]);

/// `struct pw_stream_events`, version 2.
#[repr(C)]
struct StreamEvents {
    version: u32,
    destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    state_changed: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_char)>,
    control_info: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_void)>,
    io_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *mut c_void, u32)>,
    param_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *const SpaPod)>,
    add_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut PwBuffer)>,
    remove_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut PwBuffer)>,
    process: Option<unsafe extern "C" fn(*mut c_void)>,
    drained: Option<unsafe extern "C" fn(*mut c_void)>,
    command: Option<unsafe extern "C" fn(*mut c_void, *const c_void)>,
    trigger_done: Option<unsafe extern "C" fn(*mut c_void)>,
}

static EVENTS: StreamEvents = StreamEvents {
    version: VERSION_STREAM_EVENTS,
    destroy: None,
    state_changed: Some(on_state_changed),
    control_info: None,
    io_changed: None,
    param_changed: Some(on_param_changed),
    add_buffer: None,
    remove_buffer: Some(on_remove_buffer),
    process: Some(on_process),
    drained: None,
    command: None,
    trigger_done: None,
};

/// Opaque libpipewire objects.
enum Loop {}
enum ThreadLoop {}
enum Context {}
enum Core {}
enum Stream {}
enum Properties {}

/// The functions Silt calls, looked up once.
struct Lib {
    init: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char),
    thread_loop_new: unsafe extern "C" fn(*const c_char, *const c_void) -> *mut ThreadLoop,
    thread_loop_get_loop: unsafe extern "C" fn(*mut ThreadLoop) -> *mut Loop,
    thread_loop_start: unsafe extern "C" fn(*mut ThreadLoop) -> c_int,
    thread_loop_stop: unsafe extern "C" fn(*mut ThreadLoop),
    thread_loop_lock: unsafe extern "C" fn(*mut ThreadLoop),
    thread_loop_unlock: unsafe extern "C" fn(*mut ThreadLoop),
    thread_loop_destroy: unsafe extern "C" fn(*mut ThreadLoop),
    context_new: unsafe extern "C" fn(*mut Loop, *mut Properties, usize) -> *mut Context,
    context_connect_fd: unsafe extern "C" fn(*mut Context, c_int, *mut Properties, usize) -> *mut Core,
    context_destroy: unsafe extern "C" fn(*mut Context),
    core_disconnect: unsafe extern "C" fn(*mut Core) -> c_int,
    properties_new_string: unsafe extern "C" fn(*const c_char) -> *mut Properties,
    stream_new: unsafe extern "C" fn(*mut Core, *const c_char, *mut Properties) -> *mut Stream,
    stream_add_listener: unsafe extern "C" fn(*mut Stream, *mut SpaHook, *const StreamEvents, *mut c_void),
    stream_connect: unsafe extern "C" fn(*mut Stream, c_int, u32, c_int, *mut *const SpaPod, u32) -> c_int,
    stream_update_params: unsafe extern "C" fn(*mut Stream, *mut *const SpaPod, u32) -> c_int,
    stream_dequeue_buffer: unsafe extern "C" fn(*mut Stream) -> *mut PwBuffer,
    stream_queue_buffer: unsafe extern "C" fn(*mut Stream, *mut PwBuffer) -> c_int,
    stream_destroy: unsafe extern "C" fn(*mut Stream),
}

fn lib() -> Result<&'static Lib, PipeWireError> {
    static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();
    LIB.get_or_init(load).as_ref().map_err(|error| PipeWireError::Missing(error.clone()))
}

fn load() -> Result<Lib, String> {
    // SAFETY: dlopen and dlsym take NUL-terminated names; the library stays
    // loaded for the process's life, so the pointers stay valid.
    unsafe {
        let handle = libc::dlopen(LIBRARY.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if handle.is_null() {
            let why = libc::dlerror();
            return Err(if why.is_null() { "dlopen failed".into() } else { CStr::from_ptr(why).to_string_lossy().into_owned() });
        }
        macro_rules! symbol {
            ($name:literal) => {{
                let found = libc::dlsym(handle, concat!($name, "\0").as_ptr().cast());
                if found.is_null() {
                    return Err(format!("it has no {}", $name));
                }
                function(found)
            }};
        }
        let lib = Lib {
            init: symbol!("pw_init"),
            thread_loop_new: symbol!("pw_thread_loop_new"),
            thread_loop_get_loop: symbol!("pw_thread_loop_get_loop"),
            thread_loop_start: symbol!("pw_thread_loop_start"),
            thread_loop_stop: symbol!("pw_thread_loop_stop"),
            thread_loop_lock: symbol!("pw_thread_loop_lock"),
            thread_loop_unlock: symbol!("pw_thread_loop_unlock"),
            thread_loop_destroy: symbol!("pw_thread_loop_destroy"),
            context_new: symbol!("pw_context_new"),
            context_connect_fd: symbol!("pw_context_connect_fd"),
            context_destroy: symbol!("pw_context_destroy"),
            core_disconnect: symbol!("pw_core_disconnect"),
            properties_new_string: symbol!("pw_properties_new_string"),
            stream_new: symbol!("pw_stream_new"),
            stream_add_listener: symbol!("pw_stream_add_listener"),
            stream_connect: symbol!("pw_stream_connect"),
            stream_update_params: symbol!("pw_stream_update_params"),
            stream_dequeue_buffer: symbol!("pw_stream_dequeue_buffer"),
            stream_queue_buffer: symbol!("pw_stream_queue_buffer"),
            stream_destroy: symbol!("pw_stream_destroy"),
        };
        (lib.init)(ptr::null_mut(), ptr::null_mut());
        Ok(lib)
    }
}

/// A function `dlsym` found, as its type `F`.
///
/// # Safety
/// `F` must be a function pointer of the symbol's real signature.
unsafe fn function<F: Copy>(found: *mut c_void) -> F {
    const { assert!(size_of::<F>() == size_of::<*mut c_void>()) };
    // SAFETY: same size, and the caller vouches for the signature.
    unsafe { std::mem::transmute_copy::<*mut c_void, F>(&found) }
}

/// One stream's state, touched only on PipeWire's loop thread or under its
/// lock.
struct Cast {
    lib: &'static Lib,
    stream: *mut Stream,
    hook: SpaHook,
    info: Option<VideoInfo>,
    /// The latest frame, kept out of the queue until a newer one comes: a
    /// compositor sends frames only when the window changes.
    held: *mut PwBuffer,
    error: Option<String>,
}

/// The casts of the shared windows, in the order their nodes were given.
pub struct Screen {
    lib: &'static Lib,
    thread_loop: *mut ThreadLoop,
    context: *mut Context,
    core: *mut Core,
    #[expect(clippy::vec_box, reason = "a cast's address is its listener's data, so it mustn't move")]
    casts: Vec<Box<Cast>>,
}

// SAFETY: every libpipewire object is touched under the thread loop's lock,
// or after the loop stopped.
unsafe impl Send for Screen {}

impl Screen {
    /// Starts reading `nodes` from the PipeWire remote `remote`, as
    /// `OpenPipeWireRemote` gives it.
    pub fn open(remote: OwnedFd, nodes: &[u32]) -> Result<Self, PipeWireError> {
        let lib = lib()?;
        // SAFETY: the objects are made in order, each checked, and every
        // call after the loop starts holds its lock.
        unsafe {
            let thread_loop = (lib.thread_loop_new)(c"silt-screen".as_ptr(), ptr::null());
            if thread_loop.is_null() {
                return Err(PipeWireError::Refused("no thread loop"));
            }
            let mut screen = Self { lib, thread_loop, context: ptr::null_mut(), core: ptr::null_mut(), casts: Vec::new() };
            screen.context = (lib.context_new)((lib.thread_loop_get_loop)(thread_loop), ptr::null_mut(), 0);
            if screen.context.is_null() {
                return Err(PipeWireError::Refused("no context"));
            }
            if (lib.thread_loop_start)(thread_loop) < 0 {
                return Err(PipeWireError::Refused("its loop didn't start"));
            }
            (lib.thread_loop_lock)(thread_loop);
            let opened = screen.connect(remote, nodes);
            (lib.thread_loop_unlock)(thread_loop);
            opened.map(|()| screen)
        }
    }

    /// Connects the remote and a stream for each node; under the lock.
    unsafe fn connect(&mut self, remote: OwnedFd, nodes: &[u32]) -> Result<(), PipeWireError> {
        let lib = self.lib;
        // SAFETY: the caller holds the loop's lock; the fd's ownership goes
        // to PipeWire; each cast is boxed so the hook and the listener's data
        // stay put.
        unsafe {
            self.core = (lib.context_connect_fd)(self.context, remote.into_raw_fd(), ptr::null_mut(), 0);
            if self.core.is_null() {
                return Err(PipeWireError::Refused("the portal's remote didn't connect"));
            }
            let enum_format = pod::enum_format();
            for node in nodes {
                let props = CString::new("media.type=Video media.category=Capture media.role=Screen")
                    .map_err(|_| PipeWireError::Refused("properties"))?;
                let stream = (lib.stream_new)(self.core, c"silt-screen".as_ptr(), (lib.properties_new_string)(props.as_ptr()));
                if stream.is_null() {
                    return Err(PipeWireError::Refused("no stream"));
                }
                let mut cast = Box::new(Cast {
                    lib,
                    stream,
                    hook: SpaHook([ptr::null_mut(); 6]),
                    info: None,
                    held: ptr::null_mut(),
                    error: None,
                });
                let data: *mut Cast = &raw mut *cast;
                (lib.stream_add_listener)(stream, &raw mut (*data).hook, &raw const EVENTS, data.cast());
                self.casts.push(cast);
                let mut params = [enum_format.as_ptr().cast::<SpaPod>()];
                let flags = FLAG_AUTOCONNECT | FLAG_MAP_BUFFERS;
                if (lib.stream_connect)(stream, DIRECTION_INPUT, *node, flags, params.as_mut_ptr(), 1) < 0 {
                    return Err(PipeWireError::Refused("a stream didn't connect"));
                }
            }
        }
        Ok(())
    }

    fn locked<T>(&self, read: impl FnOnce(&[Box<Cast>]) -> T) -> T {
        // SAFETY: the casts are read only while the loop can't run.
        unsafe {
            (self.lib.thread_loop_lock)(self.thread_loop);
            let value = read(&self.casts);
            (self.lib.thread_loop_unlock)(self.thread_loop);
            value
        }
    }

    /// Each window's latest frame, once every one has sent one.
    pub fn frames(&self, wait: Duration) -> Result<Vec<Tile>, PipeWireError> {
        let until = Instant::now() + wait;
        loop {
            let read: Result<Option<Vec<Tile>>, PipeWireError> = self.locked(|casts| {
                if let Some(error) = casts.iter().find_map(|cast| cast.error.clone()) {
                    return Err(PipeWireError::Stream(error));
                }
                casts.iter().map(|cast| cast.frame()).collect::<Result<Option<Vec<_>>, _>>()
            });
            if let Some(tiles) = read? {
                return Ok(tiles);
            }
            if Instant::now() >= until {
                return Err(PipeWireError::NoFrames(wait));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Cast {
    /// The held frame as a tile, or none yet.
    fn frame(&self) -> Result<Option<Tile>, PipeWireError> {
        let Some(info) = self.info else { return Ok(None) };
        if self.held.is_null() {
            return Ok(None);
        }
        // SAFETY: a held buffer stays valid until it's queued back, which
        // only happens on the loop thread, which the lock keeps out.
        unsafe {
            let buffer = (*self.held).buffer;
            if buffer.is_null() || (*buffer).n_datas == 0 {
                return Ok(None);
            }
            let data = &*(*buffer).datas;
            if data.data.is_null() {
                return Err(PipeWireError::GpuOnly);
            }
            let chunk = &*data.chunk;
            let max = data.maxsize as usize;
            let offset = (chunk.offset as usize).checked_rem(max).unwrap_or(0);
            let size = (chunk.size as usize).min(max - offset);
            let bytes = std::slice::from_raw_parts(data.data.cast::<u8>().add(offset), size);
            let stride = usize::try_from(chunk.stride).unwrap_or(0);
            let metas = match (*buffer).metas {
                metas if metas.is_null() => &[][..],
                metas => std::slice::from_raw_parts(metas, (*buffer).n_metas as usize),
            };
            let crop = metas
                .iter()
                .find(|meta| {
                    meta.kind == pod::META_VIDEO_CROP && meta.size as usize >= size_of::<SpaRegion>() && !meta.data.is_null()
                })
                .map(|meta| {
                    let region = &*meta.data.cast::<SpaRegion>();
                    pod::Crop { x: region.x, y: region.y, width: region.width, height: region.height }
                });
            Ok(pod::to_rgba(&info, stride, bytes, crop).map(|picture| Tile {
                placement: Placement {
                    size: silt_computer::Size::new(picture.width, picture.height),
                    x: picture.x,
                    y: picture.y,
                    frame: silt_computer::Size::new(info.width, info.height),
                },
                rgba: picture.rgba,
            }))
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // SAFETY: the loop is stopped first, so no callback runs while the
        // objects go, in the reverse of the order they were made.
        unsafe {
            (self.lib.thread_loop_stop)(self.thread_loop);
            for cast in &mut self.casts {
                if !cast.held.is_null() {
                    (self.lib.stream_queue_buffer)(cast.stream, cast.held);
                    cast.held = ptr::null_mut();
                }
                (self.lib.stream_destroy)(cast.stream);
            }
            if !self.core.is_null() {
                (self.lib.core_disconnect)(self.core);
            }
            if !self.context.is_null() {
                (self.lib.context_destroy)(self.context);
            }
            (self.lib.thread_loop_destroy)(self.thread_loop);
        }
    }
}

unsafe extern "C" fn on_state_changed(data: *mut c_void, _old: c_int, state: c_int, error: *const c_char) {
    // SAFETY: `data` is the cast the listener was added with.
    let cast = unsafe { &mut *data.cast::<Cast>() };
    if state == STATE_ERROR {
        let why =
            if error.is_null() { "unknown".into() } else { unsafe { CStr::from_ptr(error) }.to_string_lossy().into_owned() };
        cast.error = Some(why);
    }
}

unsafe extern "C" fn on_param_changed(data: *mut c_void, id: u32, param: *const SpaPod) {
    // SAFETY: `data` is the listener's cast and `param` a whole pod.
    let cast = unsafe { &mut *data.cast::<Cast>() };
    if param.is_null() || id != pod::PARAM_FORMAT {
        return;
    }
    let bytes = unsafe { std::slice::from_raw_parts(param.cast::<u8>(), (*param).size as usize + 8) };
    match pod::parse_format(bytes) {
        Some(info) if info.modifier.is_none() => {
            cast.info = Some(info);
            let (buffers, crop) = (pod::buffers(), pod::crop_meta());
            let mut params = [buffers.as_ptr().cast::<SpaPod>(), crop.as_ptr().cast::<SpaPod>()];
            // SAFETY: called on the loop thread, as PipeWire asks.
            unsafe { (cast.lib.stream_update_params)(cast.stream, params.as_mut_ptr(), 2) };
        }
        Some(_) => cast.error = Some(PipeWireError::GpuOnly.to_string()),
        None => cast.error = Some("it chose a format Silt doesn't read".into()),
    }
}

unsafe extern "C" fn on_remove_buffer(data: *mut c_void, buffer: *mut PwBuffer) {
    // SAFETY: `data` is the listener's cast.
    let cast = unsafe { &mut *data.cast::<Cast>() };
    if cast.held == buffer {
        cast.held = ptr::null_mut();
    }
}

unsafe extern "C" fn on_process(data: *mut c_void) {
    // SAFETY: `data` is the listener's cast; buffers are dequeued and
    // queued on the loop thread only.
    unsafe {
        let cast = &mut *data.cast::<Cast>();
        loop {
            let buffer = (cast.lib.stream_dequeue_buffer)(cast.stream);
            if buffer.is_null() {
                break;
            }
            if has_picture(buffer) {
                if !cast.held.is_null() {
                    (cast.lib.stream_queue_buffer)(cast.stream, cast.held);
                }
                cast.held = buffer;
            } else {
                (cast.lib.stream_queue_buffer)(cast.stream, buffer);
            }
        }
    }
}

/// Whether a buffer carries a picture: a cast also sends buffers that only
/// move the cursor.
unsafe fn has_picture(buffer: *mut PwBuffer) -> bool {
    // SAFETY: a dequeued buffer's fields are valid until it's queued back.
    unsafe {
        let spa = (*buffer).buffer;
        !spa.is_null() && (*spa).n_datas > 0 && {
            let data = &*(*spa).datas;
            !data.chunk.is_null() && (*data.chunk).size > 0
        }
    }
}
