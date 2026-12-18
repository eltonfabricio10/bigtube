/* Workaround for the bundled GTK (< 4.20) crashing on Wayland compositors
 * that offer linux-dmabuf v6 (KWin, Mutter on current Arch/Fedora).
 *
 * GTK binds zwp_linux_dmabuf_v1 at whatever version the compositor
 * advertises. Version 6 deprecates the main_device event, so compositors
 * stop sending it, and GTK dereferences a NULL format list in
 * linux_dmabuf_tranche_done() during gtk_init -- the AppImage segfaults
 * before any BigTube code runs (measured 2026-12-18, BigTube 2.4.58-60;
 * GDK_BACKEND=x11 worked). GTK 4.20 caps the bind at version 5; this
 * interposer applies the same cap to that one bind and forwards every
 * other request unchanged.
 *
 * Built by build-appimage.sh and loaded through LD_PRELOAD from the
 * AppRun hook, so it only affects processes started from the AppImage.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdarg.h>
#include <stdint.h>
#include <string.h>

struct wl_interface {
    const char *name;
    int version;
    int method_count;
    const void *methods;
    int event_count;
    const void *events;
};

struct wl_proxy;

typedef struct wl_proxy *(*marshal_flags_fn)(struct wl_proxy *proxy,
                                             uint32_t opcode,
                                             const struct wl_interface *interface,
                                             uint32_t version,
                                             uint32_t flags, ...);

struct wl_proxy *wl_proxy_marshal_flags(struct wl_proxy *proxy,
                                        uint32_t opcode,
                                        const struct wl_interface *interface,
                                        uint32_t version,
                                        uint32_t flags, ...)
{
    static marshal_flags_fn real_fn;
    if (!real_fn)
        real_fn = (marshal_flags_fn)dlsym(RTLD_NEXT, "wl_proxy_marshal_flags");

    /* wl_registry.bind is opcode 0 and marshals as
     * (name, interface_name, version, NULL). Cap the dmabuf bind at
     * version 5, the last one that still sends main_device. */
    if (opcode == 0 && interface && interface->name &&
        strcmp(interface->name, "zwp_linux_dmabuf_v1") == 0 && version > 5) {
        va_list ap;
        va_start(ap, flags);
        uint32_t name = va_arg(ap, uint32_t);
        va_end(ap);
        return real_fn(proxy, opcode, interface, 5, flags,
                       name, interface->name, 5, (void *)NULL);
    }

    /* Forward everything else with its original arguments. The generated
     * Wayland bindings marshal at most a handful of words; passing a
     * fixed set of pointer-sized slots is safe because the callee only
     * reads what the message signature describes. */
    va_list ap;
    va_start(ap, flags);
    void *a1 = va_arg(ap, void *);
    void *a2 = va_arg(ap, void *);
    void *a3 = va_arg(ap, void *);
    void *a4 = va_arg(ap, void *);
    void *a5 = va_arg(ap, void *);
    void *a6 = va_arg(ap, void *);
    void *a7 = va_arg(ap, void *);
    void *a8 = va_arg(ap, void *);
    va_end(ap);
    return real_fn(proxy, opcode, interface, version, flags,
                   a1, a2, a3, a4, a5, a6, a7, a8);
}
