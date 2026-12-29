/* Marker window for the TailRemote side of the head-to-head harness
 * (issue #31). Mirrors the rhYdesk harness constants: a grid of red squares
 * painted per keystroke from (400, 300), step 60, size 40, 8 columns, and a
 * moving 80x80 block bouncing along y=600. SIGUSR1 starts the motion
 * animation; SIGUSR2 dumps the current buffer to the PPM in MARKER_PPM.
 * Built against the system wayland-client. */
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <sys/mman.h>

#include <wayland-client.h>
#include "xdg-shell-client-protocol.h"

#define WIDTH 1024
#define HEIGHT 768
#define MARKER_X 400
#define MARKER_Y 300
#define MARKER_STEP 60
#define MARKER_SIZE 40
#define MARKER_COLUMNS 8
#define MOTION_Y 600
#define MOTION_SIZE 80
#define RED 0xFF0000u
#define BG 0x000000u

static struct wl_display *display;
static struct wl_compositor *compositor;
static struct wl_shm *shm;
static struct xdg_wm_base *wm_base;
static struct wl_surface *surface;
static struct wl_buffer *wl_buf;
static uint32_t *buffer;
static int motion_chained = 0;
static int kb_bound = 0;
static int keys = 0;
static volatile sig_atomic_t motion_on = 0;
static volatile sig_atomic_t dump_request = 0;
static int motion_x = 0;
static int motion_dir = 1;

static void paint(void) {
    for (int i = 0; i < keys && i < MARKER_COLUMNS * 3; ++i) {
        int col = i % MARKER_COLUMNS;
        int row = i / MARKER_COLUMNS;
        int x0 = MARKER_X + col * MARKER_STEP;
        int y0 = MARKER_Y + row * MARKER_STEP;
        for (int y = y0; y < y0 + MARKER_SIZE && y < HEIGHT; ++y)
            for (int x = x0; x < x0 + MARKER_SIZE && x < WIDTH; ++x)
                buffer[y * WIDTH + x] = 0xFF000000u | RED;
    }
    if (motion_on) {
        for (int y = MOTION_Y; y < MOTION_Y + MOTION_SIZE && y < HEIGHT; ++y)
            for (int x = motion_x; x < motion_x + MOTION_SIZE && x < WIDTH; ++x)
                buffer[y * WIDTH + x] = 0xFF000000u | RED;
    }
}

static void fill_bg(void) {
    for (int i = 0; i < WIDTH * HEIGHT; ++i) buffer[i] = 0xFF000000u | BG;
}

static void commit(void) {
    wl_surface_attach(surface, NULL, 0, 0);
    wl_surface_commit(surface);
}

static void frame_done(void *data, struct wl_callback *cb, uint32_t t) {
    (void)data; (void)t;
    wl_callback_destroy(cb);
    if (motion_on) {
        motion_x += motion_dir * 12;
        if (motion_x <= 0) { motion_x = 0; motion_dir = 1; }
        if (motion_x >= WIDTH - MOTION_SIZE) { motion_x = WIDTH - MOTION_SIZE; motion_dir = -1; }
        paint();
        wl_surface_attach(surface, wl_buf, 0, 0);
        wl_surface_commit(surface);
        struct wl_callback *next = wl_surface_frame(surface);
        wl_callback_add_listener(next, &(struct wl_callback_listener){.done = frame_done}, NULL);
    }
}

static void start_motion(void) {
    motion_on = 1;
    struct wl_callback *cb = wl_surface_frame(surface);
    wl_callback_add_listener(cb, &(struct wl_callback_listener){.done = frame_done}, NULL);
}

static void on_ping(void *data, struct xdg_wm_base *b, uint32_t serial) {
    (void)data;
    xdg_wm_base_pong(b, serial);
}
static const struct xdg_wm_base_listener wm_listener = {.ping = on_ping};

static void surface_configure(void *data, struct xdg_surface *s, uint32_t serial) {
    (void)data;
    xdg_surface_ack_configure(s, serial);
}
static const struct xdg_surface_listener xdg_surface_listener = {.configure = surface_configure};

static void toplevel_configure(void *data, struct xdg_toplevel *t, int32_t w, int32_t h, struct wl_array *state) {
    (void)data; (void)w; (void)h; (void)state;
}
static void toplevel_close(void *data, struct xdg_toplevel *t) { (void)data; (void)t; exit(0); }
static const struct xdg_toplevel_listener toplevel_listener = {.configure = toplevel_configure, .close = toplevel_close};

static void on_key(void *data, struct wl_keyboard *kb, uint32_t serial, uint32_t time, uint32_t key, uint32_t state) {
    (void)data; (void)kb; (void)serial; (void)time;
    fprintf(stderr, "marker: key %u state %u\n", key, state);
    if (state == WL_KEYBOARD_KEY_STATE_PRESSED) {
        ++keys;
        paint();
        wl_surface_attach(surface, wl_buf, 0, 0);
        wl_surface_commit(surface);
    }
}
static void on_keymap(void *data, struct wl_keyboard *kb, uint32_t format, int fd, uint32_t size) {
    (void)data; (void)kb; (void)format;
    char buf[8192];
    ssize_t n = read(fd, buf, sizeof buf);
    if (n > 0) {
        FILE *f = fopen("/tmp/marker-keymap.xkb", "w");
        if (f) { fwrite(buf, 1, n, f); fclose(f); }
        fprintf(stderr, "marker: keymap %zd bytes\n", n);
    }
    close(fd);
}
static void on_enter(void *data, struct wl_keyboard *kb, uint32_t serial, struct wl_surface *surface, struct wl_array *keys) { (void)data; (void)kb; (void)serial; (void)surface; (void)keys; }
static void on_leave(void *data, struct wl_keyboard *kb, uint32_t serial, struct wl_surface *surface) { (void)data; (void)kb; (void)serial; (void)surface; }
static void on_modifiers(void *data, struct wl_keyboard *kb, uint32_t serial, uint32_t depressed, uint32_t latched, uint32_t locked, uint32_t group) { (void)data; (void)kb; (void)serial; (void)depressed; (void)latched; (void)locked; (void)group; }
static void on_repeat(void *data, struct wl_keyboard *kb, int32_t rate, int32_t delay) { (void)data; (void)kb; (void)rate; (void)delay; }
static const struct wl_keyboard_listener keyboard_listener = {.keymap = on_keymap, .enter = on_enter, .leave = on_leave, .key = on_key, .modifiers = on_modifiers, .repeat_info = on_repeat};

static void on_caps(void *data, struct wl_seat *seat, uint32_t caps) {
    (void)data;
    fprintf(stderr, "marker: seat caps %u\n", caps);
    if (!kb_bound) {
        kb_bound = 1;
        struct wl_keyboard *kb = wl_seat_get_keyboard(seat);
        wl_keyboard_add_listener(kb, &keyboard_listener, NULL);
    }
}
static void on_name(void *data, struct wl_seat *s, const char *name) { (void)data; (void)s; (void)name; }
static const struct wl_seat_listener seat_listener = {.capabilities = on_caps, .name = on_name};

static void registry_global(void *data, struct wl_registry *r, uint32_t name, const char *iface, uint32_t version) {
    (void)data; (void)version;
    if (strcmp(iface, wl_compositor_interface.name) == 0)
        compositor = wl_registry_bind(r, name, &wl_compositor_interface, 4);
    else if (strcmp(iface, wl_shm_interface.name) == 0)
        shm = wl_registry_bind(r, name, &wl_shm_interface, 1);
    else if (strcmp(iface, xdg_wm_base_interface.name) == 0) {
        wm_base = wl_registry_bind(r, name, &xdg_wm_base_interface, 1);
        xdg_wm_base_add_listener(wm_base, &wm_listener, NULL);
    } else if (strcmp(iface, wl_seat_interface.name) == 0) {
        struct wl_seat *seat = wl_registry_bind(r, name, &wl_seat_interface, 5);
        wl_seat_add_listener(seat, &seat_listener, NULL);
    }
}
static void registry_remove(void *data, struct wl_registry *r, uint32_t name) { (void)data; (void)r; (void)name; }
static const struct wl_registry_listener registry_listener = {.global = registry_global};

static void dump_ppm(void) {
    const char *path = getenv("MARKER_PPM");
    if (!path || !path[0]) return;
    FILE *f = fopen(path, "wb");
    if (!f) return;
    fprintf(f, "P6\n%d %d\n255\n", WIDTH, HEIGHT);
    for (int i = 0; i < WIDTH * HEIGHT; ++i) {
        uint32_t px = buffer[i];
        fputc((px >> 16) & 0xFF, f);
        fputc((px >> 8) & 0xFF, f);
        fputc(px & 0xFF, f);
    }
    fclose(f);
}

static void on_signal(int sig) {
    if (sig == SIGUSR1) motion_on = 1;
    else if (sig == SIGUSR2) dump_request = 1;
}

int main(void) {
    struct sigaction sa = {.sa_handler = on_signal};
    sigaction(SIGUSR1, &sa, NULL);
    sigaction(SIGUSR2, &sa, NULL);

    display = wl_display_connect(NULL);
    if (!display) { fprintf(stderr, "marker: no wayland display\n"); return 1; }
    struct wl_registry *registry = wl_display_get_registry(display);
    wl_registry_add_listener(registry, &registry_listener, NULL);
    wl_display_roundtrip(display);
    if (!compositor || !shm || !wm_base) { fprintf(stderr, "marker: missing globals\n"); return 1; }

    size_t stride = WIDTH * 4;
    char tmpl[] = "/tmp/marker-shm-XXXXXX";
    int fd = mkstemp(tmpl);
    if (fd < 0) return 1;
    if (ftruncate(fd, stride * HEIGHT) != 0) return 1;
    buffer = mmap(NULL, stride * HEIGHT, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (buffer == MAP_FAILED) return 1;
    struct wl_shm_pool *pool = wl_shm_create_pool(shm, fd, stride * HEIGHT);
    wl_buf = wl_shm_pool_create_buffer(pool, 0, WIDTH, HEIGHT, stride, WL_SHM_FORMAT_ARGB8888);
    close(fd);
    surface = wl_compositor_create_surface(compositor);
    struct xdg_surface *xdg_surface = xdg_wm_base_get_xdg_surface(wm_base, surface);
    xdg_surface_add_listener(xdg_surface, &xdg_surface_listener, NULL);
    struct xdg_toplevel *toplevel = xdg_surface_get_toplevel(xdg_surface);
    xdg_toplevel_add_listener(toplevel, &toplevel_listener, NULL);
    xdg_toplevel_set_title(toplevel, "marker");
    xdg_toplevel_set_fullscreen(toplevel, NULL);
    wl_surface_commit(surface);
    wl_display_roundtrip(display);

    fill_bg();
    wl_surface_attach(surface, wl_buf, 0, 0);
    wl_surface_commit(surface);
    wl_display_flush(display);
    wl_display_roundtrip(display);

    for (;;) {
        if (dump_request) { dump_request = 0; dump_ppm(); }
        if (motion_on) {
            if (!motion_chained) { motion_chained = 1; start_motion(); }
            struct timespec ts = {.tv_sec = 0, .tv_nsec = 16 * 1000 * 1000L};
            nanosleep(&ts, NULL);
            wl_display_dispatch_pending(display) ? wl_display_dispatch(display) : (void)0;
            if (wl_display_prepare_read(display) == 0) {
                wl_display_read_events(display);
                wl_display_dispatch_pending(display);
            }
            continue;
        }
        if (wl_display_dispatch_pending(display)) continue;
        if (wl_display_prepare_read(display) == 0) {
            wl_display_read_events(display);
            wl_display_dispatch_pending(display);
        } else {
            struct timespec ts = {.tv_sec = 0, .tv_nsec = 20 * 1000 * 1000L};
            nanosleep(&ts, NULL);
        }
    }
    return 0;
}