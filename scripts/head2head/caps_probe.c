// caps_probe: connect to sway, bind wl_seat, print capabilities, exit.
#include <stdio.h>
#include <string.h>
#include <wayland-client.h>

static struct wl_seat *seat;
static uint32_t caps = 0xDEADBEEF;
static void on_caps(void *d, struct wl_seat *s, uint32_t c) { (void)d; (void)s; caps = c; }
static void on_name(void *d, struct wl_seat *s, const char *n) { (void)d; (void)s; (void)n; }
static const struct wl_seat_listener lst = {.capabilities = on_caps, .name = on_name};
static uint32_t seat_name = 0;
static void reg_global(void *d, struct wl_registry *r, uint32_t name, const char *iface, uint32_t ver) {
    (void)d; (void)r; (void)ver;
    if (strcmp(iface, wl_seat_interface.name) == 0) seat_name = name;
}
static const struct wl_registry_listener reg = {.global = reg_global};

int main(void) {
    struct wl_display *dl = wl_display_connect(NULL);
    if (!dl) { fprintf(stderr, "no display\n"); return 1; }
    struct wl_registry *r = wl_display_get_registry(dl);
    wl_registry_add_listener(r, &reg, NULL);
    wl_display_roundtrip(dl);
    if (!seat_name) { fprintf(stderr, "no seat\n"); return 1; }
    seat = wl_registry_bind(r, seat_name, &wl_seat_interface, 5);
    wl_seat_add_listener(seat, &lst, NULL);
    wl_display_roundtrip(dl);
    printf("caps=%u\n", caps);
    return 0;
}