//! Minimal libmpv binding for the preview player.
//!
//! Only what the player needs: create/initialize, properties, commands,
//! events and the OpenGL render API used to draw into a `GtkGLArea`.
//! Written directly against the public C API (`mpv/client.h`,
//! `mpv/render_gl.h`) so the app carries no extra crate for it; the
//! system libmpv is the only new dependency.
//!
//! Threading: an `Mpv` handle is used from the GTK main thread only.
//! The wakeup callback runs on an mpv thread and must only poke the
//! main loop (the player installs one that schedules an idle drain).

#![allow(dead_code)]

use std::ffi::{c_char, c_int, c_void, CString};
use std::ptr;

#[repr(C)]
pub struct MpvHandle {
    _private: [u8; 0],
}

#[repr(C)]
pub struct MpvRenderContext {
    _private: [u8; 0],
}

#[repr(C)]
struct MpvEvent {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

#[repr(C)]
struct MpvEventEndFile {
    reason: c_int,
    error: c_int,
    playlist_entry_id: i64,
    playlist_insert_id: i64,
    playlist_insert_num_entries: c_int,
}

#[repr(C)]
struct MpvRenderParam {
    type_: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct MpvOpenglInitParams {
    get_proc_address: Option<extern "C" fn(*mut c_void, *const c_char) -> *mut c_void>,
    get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
struct MpvOpenglFbo {
    fbo: c_int,
    w: c_int,
    h: c_int,
    internal_format: c_int,
}

pub const EVENT_NONE: i32 = 0;
pub const EVENT_SHUTDOWN: i32 = 1;
pub const EVENT_LOG_MESSAGE: i32 = 2;
pub const EVENT_GET_PROPERTY_REPLY: i32 = 3;
pub const EVENT_SET_PROPERTY_REPLY: i32 = 4;
pub const EVENT_COMMAND_REPLY: i32 = 5;
pub const EVENT_START_FILE: i32 = 6;
pub const EVENT_END_FILE: i32 = 7;
pub const EVENT_FILE_LOADED: i32 = 8;
pub const EVENT_IDLE: i32 = 11;
pub const EVENT_PLAYBACK_RESTART: i32 = 21;
pub const EVENT_PROPERTY_CHANGE: i32 = 22;

pub const END_FILE_EOF: i32 = 0;
pub const END_FILE_STOP: i32 = 2;
pub const END_FILE_QUIT: i32 = 3;
pub const END_FILE_ERROR: i32 = 4;
pub const ERROR_NOTHING_TO_PLAY: i32 = -16;
pub const END_FILE_REDIRECT: i32 = 5;

const FORMAT_NONE: c_int = 0;
const FORMAT_STRING: c_int = 1;
const FORMAT_FLAG: c_int = 3;
const FORMAT_INT64: c_int = 4;
const FORMAT_DOUBLE: c_int = 5;

const RENDER_PARAM_API_TYPE: c_int = 1;
const RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
const RENDER_PARAM_OPENGL_FBO: c_int = 3;
const RENDER_PARAM_FLIP_Y: c_int = 4;
const RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;

#[link(name = "mpv")]
extern "C" {
    fn mpv_create() -> *mut MpvHandle;
    fn mpv_initialize(ctx: *mut MpvHandle) -> c_int;
    fn mpv_terminate_destroy(ctx: *mut MpvHandle);
    fn mpv_set_option_string(
        ctx: *mut MpvHandle,
        name: *const c_char,
        data: *const c_char,
    ) -> c_int;
    fn mpv_set_property_string(
        ctx: *mut MpvHandle,
        name: *const c_char,
        data: *const c_char,
    ) -> c_int;
    fn mpv_get_property(
        ctx: *mut MpvHandle,
        name: *const c_char,
        format: c_int,
        data: *mut c_void,
    ) -> c_int;
    fn mpv_command(ctx: *mut MpvHandle, args: *const *const c_char) -> c_int;
    fn mpv_wait_event(ctx: *mut MpvHandle, timeout: f64) -> *mut MpvEvent;
    fn mpv_set_wakeup_callback(
        ctx: *mut MpvHandle,
        cb: Option<extern "C" fn(*mut c_void)>,
        d: *mut c_void,
    );
    fn mpv_error_string(error: c_int) -> *const c_char;
    fn mpv_render_context_create(
        res: *mut *mut MpvRenderContext,
        mpv: *mut MpvHandle,
        params: *mut MpvRenderParam,
    ) -> c_int;
    fn mpv_render_context_set_update_callback(
        ctx: *mut MpvRenderContext,
        callback: Option<extern "C" fn(*mut c_void)>,
        callback_ctx: *mut c_void,
    );
    fn mpv_render_context_update(ctx: *mut MpvRenderContext) -> u64;
    fn mpv_render_context_render(ctx: *mut MpvRenderContext, params: *mut MpvRenderParam) -> c_int;
    fn mpv_render_context_free(ctx: *mut MpvRenderContext);
}

fn cstring(s: &str) -> CString {
    // URLs and option values never carry NUL; strip defensively instead
    // of failing playback.
    CString::new(s.replace('\0', "")).expect("no NUL after strip")
}

pub fn error_string(error: i32) -> String {
    unsafe {
        let ptr = mpv_error_string(error);
        if ptr.is_null() {
            return format!("mpv error {error}");
        }
        std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned()
    }
}

/// One drained mpv event, reduced to what the player reacts to.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    FileLoaded,
    PlaybackRestart,
    EndFile { reason: i32, error: i32 },
    Idle,
    Shutdown,
    Other(i32),
}

pub struct Mpv {
    handle: *mut MpvHandle,
}

impl Mpv {
    /// Switch the hook executable for subsequent loads. The hook observes
    /// script-opts changes and clears its cached executable path.
    pub fn set_preview_ytdl_path(&self, path: &str) {
        let opts = format!("ytdl_hook-all_formats=no,ytdl_hook-ytdl_path={path}");
        let rc = self.set_property("script-opts", &opts);
        if rc < 0 {
            tracing::warn!("mpv script-opts update refused: {}", error_string(rc));
        }
    }

    /// Create and initialize a handle configured for embedded preview:
    /// libmpv video output (rendered by us into a GtkGLArea), no OSC,
    /// no key bindings. The ytdl hook stays ON: mpv itself resolves web
    /// URLs through yt-dlp, the way big-multimedia plays YouTube
    /// (measured 2026-12-28: our own visionos extraction + bounded-range
    /// proxy took HTTP 403 on the second chunk and killed audio+video).
    pub fn new(ytdl_path: Option<&str>) -> Result<Self, String> {
        // libmpv refuses a non-C LC_NUMERIC (mpv_create returns NULL);
        // GTK sets the locale from the environment at startup.
        unsafe {
            extern "C" {
                fn setlocale(
                    category: i32,
                    locale: *const std::ffi::c_char,
                ) -> *mut std::ffi::c_char;
            }
            const LC_NUMERIC: i32 = 1;
            setlocale(LC_NUMERIC, c"C".as_ptr());
        }
        let handle = unsafe { mpv_create() };
        if handle.is_null() {
            return Err("mpv_create failed".into());
        }
        let mpv = Self { handle };
        for (name, value) in [
            ("vo", "libmpv"),
            ("osc", "no"),
            ("input-default-bindings", "no"),
            ("input-vo-keyboard", "no"),
            ("terminal", "no"),
            ("ytdl", "yes"),
            ("ytdl-format", crate::preview_cache::FORMAT),
            // The bundled ytdl hook otherwise requests subtitles for every
            // language on every preview. A non-matching language prevents
            // that work while retaining the selected audio/video streams.
            ("ytdl-raw-options", "sub-langs=none"),
            ("idle", "yes"),
            ("keep-open", "no"),
            ("cache", "yes"),
            ("demuxer-max-bytes", "64MiB"),
            ("demuxer-max-back-bytes", "32MiB"),
            ("audio-client-name", "BigTube"),
            ("volume-max", "150"),
            // big-multimedia apply_video_options, except hwdec: auto-safe
            // delivered no frames under Xvfb here, preview is capped at 360p.
            ("hwdec", "no"),
            ("gpu-hwdec-interop", "auto"),
            ("dither-depth", "no"),
            ("correct-downscaling", "no"),
            ("sigmoid-upscaling", "no"),
            ("linear-downscaling", "no"),
            ("hdr-compute-peak", "no"),
            ("scale", "bilinear"),
            ("dscale", "bilinear"),
            ("fbo-format", "rgba8"),
            ("video-sync", "audio"),
            ("video-timing-offset", "0"),
            ("interpolation", "no"),
            ("vd-lavc-dr", "auto"),
            ("hwdec-extra-frames", "2"),
        ] {
            let rc = mpv.set_option(name, value);
            if rc < 0 {
                tracing::warn!("mpv option {name}={value} refused: {}", error_string(rc));
            }
        }
        if let Ok(log) = std::env::var("BIGTUBE_MPV_LOG") {
            let _ = mpv.set_option("log-file", &log);
            let level =
                std::env::var("BIGTUBE_MPV_LOG_LEVEL").unwrap_or_else(|_| "all=warn".to_string());
            let rc = mpv.set_option("msg-level", &level);
            if rc < 0 {
                tracing::warn!("mpv log level refused: {}", error_string(rc));
            }
        }
        // Avoid constructing tracks for every available format in preview.
        let mut opts = "ytdl_hook-all_formats=no".to_string();
        if let Some(path) = ytdl_path {
            opts.push_str(&format!(",ytdl_hook-ytdl_path={path}"));
        }
        let rc = mpv.set_option("script-opts", &opts);
        if rc < 0 {
            tracing::warn!("mpv script-opts refused: {}", error_string(rc));
        }
        let rc = unsafe { mpv_initialize(handle) };
        if rc < 0 {
            return Err(format!("mpv_initialize failed: {}", error_string(rc)));
        }
        Ok(mpv)
    }

    fn set_option(&self, name: &str, value: &str) -> i32 {
        unsafe {
            mpv_set_option_string(self.handle, cstring(name).as_ptr(), cstring(value).as_ptr())
        }
    }

    pub fn set_property(&self, name: &str, value: &str) -> i32 {
        unsafe {
            mpv_set_property_string(self.handle, cstring(name).as_ptr(), cstring(value).as_ptr())
        }
    }

    pub fn set_flag(&self, name: &str, value: bool) -> i32 {
        self.set_property(name, if value { "yes" } else { "no" })
    }

    pub fn get_double(&self, name: &str) -> Option<f64> {
        let mut value = 0f64;
        let rc = unsafe {
            mpv_get_property(
                self.handle,
                cstring(name).as_ptr(),
                FORMAT_DOUBLE,
                &mut value as *mut f64 as *mut c_void,
            )
        };
        (rc >= 0).then_some(value)
    }

    pub fn get_flag(&self, name: &str) -> Option<bool> {
        let mut value: c_int = 0;
        let rc = unsafe {
            mpv_get_property(
                self.handle,
                cstring(name).as_ptr(),
                FORMAT_FLAG,
                &mut value as *mut c_int as *mut c_void,
            )
        };
        (rc >= 0).then_some(value != 0)
    }

    pub fn get_string(&self, name: &str) -> Option<String> {
        let mut ptr: *mut c_char = ptr::null_mut();
        let rc = unsafe {
            mpv_get_property(
                self.handle,
                cstring(name).as_ptr(),
                FORMAT_STRING,
                &mut ptr as *mut *mut c_char as *mut c_void,
            )
        };
        if rc < 0 || ptr.is_null() {
            return None;
        }
        let text = unsafe { std::ffi::CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned();
        // mpv strings are freed with mpv_free; leaking a short property
        // string per call would add up on a 500ms tick, so free it.
        unsafe { mpv_free(ptr as *mut c_void) };
        Some(text)
    }

    pub fn command(&self, args: &[&str]) -> i32 {
        let owned: Vec<CString> = args.iter().map(|a| cstring(a)).collect();
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|a| a.as_ptr()).collect();
        ptrs.push(ptr::null());
        unsafe { mpv_command(self.handle, ptrs.as_ptr()) }
    }

    /// Load `url`, replacing whatever is playing. `audio_url` adds a
    /// separate audio stream in the same load,
    /// so the two start in sync instead of racing an `audio-add`.
    pub fn load(&self, url: &str, audio_url: Option<&str>) -> i32 {
        // `audio-files` is set before the load (and cleared after) so
        // the separate audio starts in sync; the per-file options form
        // of loadfile needs a newer mpv than some distros ship.
        match audio_url {
            Some(audio) => {
                self.set_property("audio-files", &escape_option_value(audio));
                let rc = self.command(&["loadfile", url, "replace"]);
                self.command(&["change-list", "audio-files", "clr"]);
                rc
            }
            None => {
                // An empty-string audio-files entry left aid=no after a
                // reload (harness 2026-12-28); clear the list properly.
                self.command(&["change-list", "audio-files", "clr"]);
                self.command(&["loadfile", url, "replace"])
            }
        }
    }

    pub fn stop(&self) {
        self.command(&["stop"]);
    }

    pub fn seek_absolute(&self, seconds: f64) {
        self.command(&["seek", &format!("{seconds:.3}"), "absolute+exact"]);
    }

    /// Install the wakeup callback. It runs on an mpv thread: it must
    /// only signal the main loop, never touch GTK or this handle.
    pub fn set_wakeup(&self, cb: extern "C" fn(*mut c_void), ctx: *mut c_void) {
        unsafe { mpv_set_wakeup_callback(self.handle, Some(cb), ctx) };
    }

    /// Drain every pending event without blocking.
    pub fn drain_events(&self) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            let event = unsafe { mpv_wait_event(self.handle, 0.0) };
            if event.is_null() {
                break;
            }
            let (id, error, data) = unsafe { ((*event).event_id, (*event).error, (*event).data) };
            match id {
                EVENT_NONE => break,
                EVENT_FILE_LOADED => events.push(Event::FileLoaded),
                EVENT_PLAYBACK_RESTART => events.push(Event::PlaybackRestart),
                EVENT_IDLE => events.push(Event::Idle),
                EVENT_SHUTDOWN => events.push(Event::Shutdown),
                EVENT_END_FILE => {
                    // The real error lives in the end-file struct;
                    // mpv_event.error is 0 ("success") here, which the
                    // player then showed as an error dialog (2026-12-28).
                    let (reason, error) = if data.is_null() {
                        (END_FILE_ERROR, error)
                    } else {
                        let end = unsafe { &*(data as *const MpvEventEndFile) };
                        (end.reason, end.error)
                    };
                    events.push(Event::EndFile { reason, error });
                }
                other => events.push(Event::Other(other)),
            }
        }
        events
    }

    /// Create the OpenGL render context. The GL context must be current.
    pub fn create_render_context(&self) -> Result<RenderContext, String> {
        let api = cstring("opengl");
        let mut init = MpvOpenglInitParams {
            get_proc_address: Some(gl_get_proc_address),
            get_proc_address_ctx: ptr::null_mut(),
        };
        let mut params = [
            MpvRenderParam {
                type_: RENDER_PARAM_API_TYPE,
                data: api.as_ptr() as *mut c_void,
            },
            MpvRenderParam {
                type_: RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: &mut init as *mut MpvOpenglInitParams as *mut c_void,
            },
            MpvRenderParam {
                type_: 0,
                data: ptr::null_mut(),
            },
        ];
        let mut ctx: *mut MpvRenderContext = ptr::null_mut();
        let rc = unsafe { mpv_render_context_create(&mut ctx, self.handle, params.as_mut_ptr()) };
        if rc < 0 || ctx.is_null() {
            return Err(format!(
                "mpv_render_context_create failed: {}",
                error_string(rc)
            ));
        }
        Ok(RenderContext { ctx })
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        unsafe { mpv_terminate_destroy(self.handle) };
    }
}

extern "C" {
    fn mpv_free(data: *mut c_void);
}

/// Escape a value for mpv's per-file options string (`key=value,...`):
/// `%<len>%<value>` is mpv's length-prefixed form and needs no escaping
/// of commas or equals signs inside URLs.
fn escape_option_value(value: &str) -> String {
    format!("%{}%{}", value.len(), value)
}

pub struct RenderContext {
    ctx: *mut MpvRenderContext,
}

impl RenderContext {
    pub fn set_update_callback(&self, cb: extern "C" fn(*mut c_void), ctx: *mut c_void) {
        unsafe { mpv_render_context_set_update_callback(self.ctx, Some(cb), ctx) };
    }

    /// Render one frame into framebuffer `fbo` at `width`x`height`
    /// device pixels. The GL context must be current.
    pub fn render(&self, fbo: i32, width: i32, height: i32) -> bool {
        let mut fbo_param = MpvOpenglFbo {
            fbo,
            w: width,
            h: height,
            internal_format: 0,
        };
        // No flip: mpv draws into our own texture and GTK samples it
        // as a paintable. flip=1 was for the old GtkGLArea default
        // framebuffer and put the shared texture upside down in both
        // the miniature and the window (2026-12-28).
        let mut flip: c_int = 0;
        let mut block: c_int = 0;
        let mut params = [
            MpvRenderParam {
                type_: RENDER_PARAM_OPENGL_FBO,
                data: &mut fbo_param as *mut MpvOpenglFbo as *mut c_void,
            },
            MpvRenderParam {
                type_: RENDER_PARAM_FLIP_Y,
                data: &mut flip as *mut c_int as *mut c_void,
            },
            MpvRenderParam {
                type_: RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: &mut block as *mut c_int as *mut c_void,
            },
            MpvRenderParam {
                type_: 0,
                data: ptr::null_mut(),
            },
        ];
        let rc = unsafe { mpv_render_context_render(self.ctx, params.as_mut_ptr()) };
        if rc < 0 {
            tracing::warn!("mpv render failed: {}", error_string(rc));
        }
        rc >= 0
    }

    pub fn update(&self) -> u64 {
        unsafe { mpv_render_context_update(self.ctx) }
    }
}

impl Drop for RenderContext {
    fn drop(&mut self) {
        unsafe { mpv_render_context_free(self.ctx) };
    }
}

/// Resolve GL entry points for mpv through libepoxy, which GTK itself
/// uses on both Wayland (EGL) and X11 (GLX/EGL). Loaded once by name so
/// we do not link epoxy directly.
extern "C" fn gl_get_proc_address(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    type GetProcAddress = unsafe extern "C" fn(*const c_char) -> *mut c_void;
    static RESOLVER: std::sync::OnceLock<Option<GetProcAddress>> = std::sync::OnceLock::new();
    let resolver = RESOLVER.get_or_init(|| unsafe {
        for (lib_name, symbol) in [
            ("libepoxy.so.0", "epoxy_get_proc_address"),
            ("libEGL.so.1", "eglGetProcAddress"),
            ("libGL.so.1", "glXGetProcAddressARB"),
        ] {
            let lib = dlopen(cstring(lib_name).as_ptr(), RTLD_NOW | RTLD_GLOBAL);
            if lib.is_null() {
                continue;
            }
            let sym = dlsym(lib, cstring(symbol).as_ptr());
            if !sym.is_null() {
                return Some(std::mem::transmute::<*mut c_void, GetProcAddress>(sym));
            }
        }
        None
    });
    match resolver {
        Some(get) => unsafe { get(name) },
        None => ptr::null_mut(),
    }
}

/// GL entry point by name, through the same epoxy path mpv uses.
pub fn gl_proc(name: &str) -> *mut c_void {
    gl_get_proc_address(ptr::null_mut(), cstring(name).as_ptr())
}

/// Symbol from any already-loaded library (RTLD_DEFAULT), for GTK
/// entry points newer than the crate bindings we compile against.
pub fn symbol(name: &str) -> Option<*mut c_void> {
    let ptr = unsafe { dlsym(ptr::null_mut(), cstring(name).as_ptr()) };
    if ptr.is_null() {
        None
    } else {
        Some(ptr)
    }
}

const RTLD_NOW: c_int = 2;
const RTLD_GLOBAL: c_int = 0x100;

extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// Current GL framebuffer binding, for rendering into GtkGLArea's FBO.
/// Resolved through the same epoxy path mpv uses.
pub fn current_framebuffer() -> i32 {
    type GlGetIntegerv = unsafe extern "C" fn(u32, *mut c_int);
    const GL_FRAMEBUFFER_BINDING: u32 = 0x8CA6;
    let name = cstring("glGetIntegerv");
    let ptr = gl_get_proc_address(ptr::null_mut(), name.as_ptr());
    if ptr.is_null() {
        return 0;
    }
    let get: GlGetIntegerv = unsafe { std::mem::transmute(ptr) };
    let mut fbo: c_int = 0;
    unsafe { get(GL_FRAMEBUFFER_BINDING, &mut fbo) };
    fbo
}

pub fn current_viewport() -> [i32; 4] {
    type GlGetIntegerv = unsafe extern "C" fn(u32, *mut c_int);
    const GL_VIEWPORT: u32 = 0x0BA2;
    let name = cstring("glGetIntegerv");
    let ptr = gl_get_proc_address(ptr::null_mut(), name.as_ptr());
    if ptr.is_null() {
        return [0; 4];
    }
    let get: GlGetIntegerv = unsafe { std::mem::transmute(ptr) };
    let mut vp = [0 as c_int; 4];
    unsafe { get(GL_VIEWPORT, vp.as_mut_ptr()) };
    vp
}

/// Force the framebuffer alpha to opaque after mpv renders: the
/// GLArea rides as an overlay child in the video window, and a
/// zero-alpha frame composites as black there (2026-12-28).
pub fn force_opaque() {
    type GlColorMask = unsafe extern "C" fn(u8, u8, u8, u8);
    type GlClearColor = unsafe extern "C" fn(f32, f32, f32, f32);
    type GlClear = unsafe extern "C" fn(u32);
    const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
    let resolve = |name: &str| gl_get_proc_address(ptr::null_mut(), cstring(name).as_ptr());
    let (mask, color, clear) = (
        resolve("glColorMask"),
        resolve("glClearColor"),
        resolve("glClear"),
    );
    if mask.is_null() || color.is_null() || clear.is_null() {
        return;
    }
    unsafe {
        let mask: GlColorMask = std::mem::transmute(mask);
        let color: GlClearColor = std::mem::transmute(color);
        let clear: GlClear = std::mem::transmute(clear);
        mask(0, 0, 0, 1);
        color(0.0, 0.0, 0.0, 1.0);
        clear(GL_COLOR_BUFFER_BIT);
        mask(1, 1, 1, 1);
    }
}

pub fn center_pixel(w: i32, h: i32) -> [u8; 4] {
    type GlReadPixels = unsafe extern "C" fn(i32, i32, i32, i32, u32, u32, *mut c_void);
    const GL_RGBA: u32 = 0x1908;
    const GL_UNSIGNED_BYTE: u32 = 0x1401;
    let ptr = gl_get_proc_address(ptr::null_mut(), cstring("glReadPixels").as_ptr());
    if ptr.is_null() {
        return [0; 4];
    }
    let read: GlReadPixels = unsafe { std::mem::transmute(ptr) };
    let mut px = [0u8; 4];
    unsafe {
        read(
            w / 2,
            h / 2,
            1,
            1,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            px.as_mut_ptr() as *mut c_void,
        )
    };
    px
}
