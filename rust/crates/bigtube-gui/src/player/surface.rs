//! Fixed video surface: mpv renders once into our own GL texture and
//! every place that shows video displays that same texture.
//!
//! The wrong way (until 2026-12-28) was one `GtkGLArea` reparented
//! between the miniature and the video window: moving it unrealized
//! the area, freed mpv's render context, killed the stream and forced
//! a reload at the same position — the visible delay on every switch,
//! plus a black window while it recovered. The big-multimedia way is
//! a texture handed to the compositor: here the miniature is a
//! `GtkPicture` and the video window wraps its picture in
//! `GtkGraphicsOffload`, both sharing one paintable. Nothing moves,
//! nothing reloads; switching places only changes which picture is
//! on screen.
//!
//! The GLArea stays permanently in the miniature clamp, covered, as
//! the owner of the GL context mpv renders with. It never moves, so
//! the render context is created once and lives for the process.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use adw::prelude::*;
use gtk::gdk;
use gtk::glib;

use crate::mpv::{self, RenderContext};

/// One rendered frame texture plus the FBO mpv draws into.
#[derive(Default)]
struct FrameTarget {
    fbo: u32,
    texture: u32,
    sync: usize,
    width: i32,
    height: i32,
}

pub(crate) struct VideoSurface {
    area: gtk::GLArea,
    mini_picture: gtk::Picture,
    window_picture: gtk::Picture,
    render: RefCell<Option<RenderContext>>,
    target: RefCell<FrameTarget>,
    // GTK may retain a frame after the next render. Only recycle its GL
    // resources after the texture's release callback has run.
    released: Arc<Mutex<Vec<FrameTarget>>>,
    /// Render size requested by whoever is visible (window > miniature).
    want: Cell<(i32, i32)>,
    frame_pending: Cell<bool>,
    has_frame: Cell<bool>,
    last_render_size: Cell<(i32, i32)>,
}

impl VideoSurface {
    pub(super) fn new(area: gtk::GLArea) -> Rc<Self> {
        let mini_picture = gtk::Picture::new();
        mini_picture.set_content_fit(gtk::ContentFit::Cover);
        mini_picture.set_can_shrink(true);
        let window_picture = gtk::Picture::new();
        window_picture.set_content_fit(gtk::ContentFit::Contain);
        window_picture.set_can_shrink(true);
        window_picture.set_hexpand(true);
        window_picture.set_vexpand(true);
        Rc::new(Self {
            area,
            mini_picture,
            window_picture,
            render: RefCell::new(None),
            target: RefCell::new(FrameTarget::default()),
            released: Arc::new(Mutex::new(Vec::new())),
            want: Cell::new((640, 360)),
            frame_pending: Cell::new(false),
            has_frame: Cell::new(false),
            last_render_size: Cell::new((0, 0)),
        })
    }

    pub(super) fn mini_picture(&self) -> &gtk::Picture {
        &self.mini_picture
    }

    pub(super) fn reset_frame(&self) {
        self.has_frame.set(false);
    }

    pub(super) fn has_frame(&self) -> bool {
        self.has_frame.get()
    }

    pub(super) fn set_pip_crop(&self, enabled: bool) {
        self.window_picture.set_content_fit(if enabled {
            gtk::ContentFit::Cover
        } else {
            gtk::ContentFit::Contain
        });
    }

    /// Render through GTK's normal scene graph. GraphicsOffload can
    /// reject cropped source rectangles when the PiP uses Cover.
    pub(super) fn window_widget(&self) -> gtk::Widget {
        self.window_picture.clone().upcast()
    }

    pub(super) fn realize(&self) {
        self.area.realize();
    }

    pub(super) fn want_size(&self, width: i32, height: i32) {
        if width > 0 && height > 0 {
            self.want.set((width, height));
        }
    }

    /// Create mpv's render context once, on the permanent area.
    pub(super) fn attach(self: &Rc<Self>, mpv: &Rc<mpv::Mpv>) {
        let surface = self.clone();
        let mpv = mpv.clone();
        self.area.connect_realize(move |area| {
            if surface.render.borrow().is_some() {
                return;
            }
            area.make_current();
            if let Some(error) = area.error() {
                tracing::warn!("playback video surface failed: {error}");
                return;
            }
            match mpv.create_render_context() {
                Ok(ctx) => {
                    // mpv calls this from its own thread when a new
                    // frame is ready; only poke the main loop. The
                    // surface reference is leaked on purpose: the
                    // callback must never dangle, and one reference
                    // for the process lifetime is the bounded cost.
                    let leaked: &'static Rc<VideoSurface> = Box::leak(Box::new(surface.clone()));
                    ctx.set_update_callback(
                        frame_ready,
                        leaked as *const Rc<VideoSurface> as *mut c_void,
                    );
                    surface.render.replace(Some(ctx));
                    // Leaving our context current collides with GSK's
                    // own GL renderer (big-multimedia measured frozen
                    // UI + no video, audio playing).
                    gdk::GLContext::clear_current();
                    surface.request_frame();
                }
                Err(error) => tracing::warn!("mpv render context failed: {error}"),
            }
        });
        // The area itself never shows a frame — pictures do. Its
        // render signal only keeps GTK from painting black over the
        // miniature before the cover/picture stack settles.
        self.area.connect_render(|_, _| glib::Propagation::Stop);
    }

    /// Ask for the next frame on the main loop (coalesced).
    pub(super) fn request_frame(self: &Rc<Self>) {
        if self.frame_pending.replace(true) {
            return;
        }
        let surface = self.clone();
        glib::idle_add_local_once(move || {
            surface.frame_pending.set(false);
            surface.render_frame();
        });
    }

    fn render_frame(&self) {
        let render = self.render.borrow();
        let Some(ctx) = render.as_ref() else {
            return;
        };
        if !self.area.is_realized() {
            return;
        }
        self.area.make_current();
        if self.area.error().is_some() {
            return;
        }
        let update = ctx.update();
        let (width, height) = self.want.get();
        // A resize or the first frame still needs a render. Otherwise an
        // idle request without a new mpv frame only invalidates GTK again.
        if update & 1 == 0 && self.has_frame.get() && self.last_render_size.get() == (width, height)
        {
            gdk::GLContext::clear_current();
            return;
        }
        let mut target = self.target.borrow_mut();
        let mut released = self.released.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(frame) = released.pop() {
            *target = frame;
            target.clear_sync();
        }
        // Keep a small pool to avoid allocating a texture on every frame.
        // Destroy stale sizes and excess buffers with the GL context current.
        let mut i = 0;
        while i < released.len() {
            if released[i].width != width || released[i].height != height || i >= 3 {
                let mut frame = released.swap_remove(i);
                frame.destroy();
            } else {
                i += 1;
            }
        }
        drop(released);
        if !target.ensure(width, height) {
            gdk::GLContext::clear_current();
            return;
        }
        let rendered = ctx.render(target.fbo as i32, target.width, target.height);
        mpv::force_opaque();
        target.sync = gl::frame_fence();
        let texture = self.area.context().map(|context| {
            let frame = std::mem::take(&mut *target);
            let released = self.released.clone();
            frame.into_paintable(&context, released)
        });
        drop(target);
        gdk::GLContext::clear_current();
        if let Some(texture) = texture {
            self.last_render_size.set((width, height));
            self.mini_picture.set_paintable(Some(&texture));
            self.window_picture.set_paintable(Some(&texture));
            // MPV_RENDER_UPDATE_FRAME indicates a newly available frame.
            if rendered && update & 1 != 0 {
                self.has_frame.set(true);
            }
        }
    }
}

extern "C" fn frame_ready(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    let addr = ctx as usize;
    glib::idle_add_once(move || {
        let surface = unsafe { &*(addr as *const Rc<VideoSurface>) };
        surface.request_frame();
    });
}

impl FrameTarget {
    /// (Re)allocate the texture/FBO at the requested size. The GL
    /// context must be current.
    fn ensure(&mut self, width: i32, height: i32) -> bool {
        if self.fbo != 0 && self.width == width && self.height == height {
            gl::bind_framebuffer(self.fbo);
            return true;
        }
        self.destroy();
        let texture = gl::gen_texture();
        if texture == 0 {
            return false;
        }
        gl::bind_texture(texture);
        gl::tex_image(width, height);
        gl::tex_params();
        let fbo = gl::gen_framebuffer();
        if fbo == 0 {
            gl::delete_texture(texture);
            return false;
        }
        gl::bind_framebuffer(fbo);
        gl::framebuffer_texture(texture);
        if !gl::framebuffer_complete() {
            gl::bind_framebuffer(0);
            gl::delete_framebuffer(fbo);
            gl::delete_texture(texture);
            return false;
        }
        self.fbo = fbo;
        self.texture = texture;
        self.width = width;
        self.height = height;
        true
    }

    fn destroy(&mut self) {
        self.clear_sync();
        if self.fbo != 0 {
            gl::delete_framebuffer(self.fbo);
            self.fbo = 0;
        }
        if self.texture != 0 {
            gl::delete_texture(self.texture);
            self.texture = 0;
        }
        self.width = 0;
        self.height = 0;
    }

    fn clear_sync(&mut self) {
        if self.sync != 0 {
            gl::delete_sync(self.sync);
            self.sync = 0;
        }
    }

    /// GTK owns the use of this frame until the release callback runs.
    fn into_paintable(
        self,
        context: &gdk::GLContext,
        released: Arc<Mutex<Vec<FrameTarget>>>,
    ) -> gdk::Texture {
        unsafe {
            let mut builder = gdk::GLTextureBuilder::new()
                .set_context(Some(context))
                .set_id(self.texture)
                .set_width(self.width)
                .set_height(self.height)
                .set_format(gdk::MemoryFormat::R8g8b8a8);
            if self.sync != 0 {
                builder = builder.set_sync(Some(self.sync as *const c_void));
            }
            builder.build_with_release_func(move || {
                released
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(self);
            })
        }
    }
}

/// The handful of GL entry points the frame target needs, resolved
/// through the same epoxy path mpv uses (no direct GL link).
mod gl {
    use std::ffi::c_void;

    use crate::mpv;

    const TEXTURE_2D: u32 = 0x0DE1;
    const RGBA8: i32 = 0x8058;
    const RGBA: u32 = 0x1908;
    const UNSIGNED_BYTE: u32 = 0x1401;
    const TEXTURE_MIN_FILTER: u32 = 0x2801;
    const TEXTURE_MAG_FILTER: u32 = 0x2800;
    const TEXTURE_WRAP_S: u32 = 0x2802;
    const TEXTURE_WRAP_T: u32 = 0x2803;
    const LINEAR: i32 = 0x2601;
    const CLAMP_TO_EDGE: i32 = 0x812F;
    const FRAMEBUFFER: u32 = 0x8D40;
    const COLOR_ATTACHMENT0: u32 = 0x8CE0;
    const FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;

    pub(super) fn frame_fence() -> usize {
        type Fence = unsafe extern "C" fn(u32, u32) -> *mut c_void;
        type Flush = unsafe extern "C" fn();
        if let (Some(fence), Some(flush)) = (proc::<Fence>("glFenceSync"), proc::<Flush>("glFlush"))
        {
            let sync = unsafe { fence(0x9117, 0) };
            if !sync.is_null() {
                unsafe { flush() };
                return sync as usize;
            }
        }
        // Fall back to a full GPU wait if fences are unavailable.
        type F = unsafe extern "C" fn();
        if let Some(f) = proc::<F>("glFinish") {
            unsafe { f() };
        }
        0
    }

    pub(super) fn delete_sync(sync: usize) {
        type F = unsafe extern "C" fn(*mut c_void);
        if let Some(f) = proc::<F>("glDeleteSync") {
            unsafe { f(sync as *mut c_void) };
        }
    }

    fn proc<T>(name: &str) -> Option<T> {
        let ptr = mpv::gl_proc(name);
        if ptr.is_null() {
            None
        } else {
            Some(unsafe { std::mem::transmute_copy(&ptr) })
        }
    }

    pub(super) fn gen_texture() -> u32 {
        type F = unsafe extern "C" fn(i32, *mut u32);
        let mut id = 0;
        if let Some(f) = proc::<F>("glGenTextures") {
            unsafe { f(1, &mut id) };
        }
        id
    }

    pub(super) fn delete_texture(id: u32) {
        type F = unsafe extern "C" fn(i32, *const u32);
        if let Some(f) = proc::<F>("glDeleteTextures") {
            unsafe { f(1, &id) };
        }
    }

    pub(super) fn bind_texture(id: u32) {
        type F = unsafe extern "C" fn(u32, u32);
        if let Some(f) = proc::<F>("glBindTexture") {
            unsafe { f(TEXTURE_2D, id) };
        }
    }

    pub(super) fn tex_image(width: i32, height: i32) {
        type F = unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void);
        if let Some(f) = proc::<F>("glTexImage2D") {
            unsafe {
                f(
                    TEXTURE_2D,
                    0,
                    RGBA8,
                    width,
                    height,
                    0,
                    RGBA,
                    UNSIGNED_BYTE,
                    std::ptr::null(),
                )
            };
        }
    }

    pub(super) fn tex_params() {
        type F = unsafe extern "C" fn(u32, u32, i32);
        if let Some(f) = proc::<F>("glTexParameteri") {
            unsafe {
                f(TEXTURE_2D, TEXTURE_MIN_FILTER, LINEAR);
                f(TEXTURE_2D, TEXTURE_MAG_FILTER, LINEAR);
                f(TEXTURE_2D, TEXTURE_WRAP_S, CLAMP_TO_EDGE);
                f(TEXTURE_2D, TEXTURE_WRAP_T, CLAMP_TO_EDGE);
            }
        }
    }

    pub(super) fn gen_framebuffer() -> u32 {
        type F = unsafe extern "C" fn(i32, *mut u32);
        let mut id = 0;
        if let Some(f) = proc::<F>("glGenFramebuffers") {
            unsafe { f(1, &mut id) };
        }
        id
    }

    pub(super) fn delete_framebuffer(id: u32) {
        type F = unsafe extern "C" fn(i32, *const u32);
        if let Some(f) = proc::<F>("glDeleteFramebuffers") {
            unsafe { f(1, &id) };
        }
    }

    pub(super) fn bind_framebuffer(id: u32) {
        type F = unsafe extern "C" fn(u32, u32);
        if let Some(f) = proc::<F>("glBindFramebuffer") {
            unsafe { f(FRAMEBUFFER, id) };
        }
    }

    pub(super) fn framebuffer_texture(texture: u32) {
        type F = unsafe extern "C" fn(u32, u32, u32, u32, i32);
        if let Some(f) = proc::<F>("glFramebufferTexture2D") {
            unsafe { f(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, texture, 0) };
        }
    }

    pub(super) fn framebuffer_complete() -> bool {
        type F = unsafe extern "C" fn(u32) -> u32;
        match proc::<F>("glCheckFramebufferStatus") {
            Some(f) => (unsafe { f(FRAMEBUFFER) }) == FRAMEBUFFER_COMPLETE,
            None => false,
        }
    }
}
