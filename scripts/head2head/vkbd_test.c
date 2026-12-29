// vkbd_test: bind sway's virtual-keyboard manager, push a minimal keymap, send KEY_A.
#include <stdio.h>
#include <stdlib.h>
#include <wayland-client.h>
#include <fcntl.h>
#include <string.h>
#include <unistd.h>
#include "virtual-keyboard-unstable-v1-client-protocol.h"

static const char *KEYMAP =
"xkb_keymap {\n"
"  xkb_keycodes \"minimal\" {\n"
"    minimum = 9;\n"
"    maximum = 255;\n"
"    <AD01> = 30;\n"
"  };\n"
"  xkb_types \"minimal\" {\n"
"    type \"ONE_LEVEL\" {\n"
"      modifiers = none;\n"
"      level_name[1] = \"One Level\";\n"
"      map[1] = 1;\n"
"    };\n"
"  };\n"
"  xkb_symbols \"minimal\" {\n"
"    name[1] = \"Minimal\";\n"
"    key <AD01> { [ a ] };\n"
"  };\n"
"};\n";

static uint32_t g_vkbd_name = 0, g_seat_name = 0;
static void reg_global(void *d, struct wl_registry *r, uint32_t name, const char *iface, uint32_t ver) {
    (void)d; (void)r; (void)ver;
    if (strcmp(iface, zwp_virtual_keyboard_manager_v1_interface.name) == 0) g_vkbd_name = name;
    if (strcmp(iface, wl_seat_interface.name) == 0) g_seat_name = name;
}
static const struct wl_registry_listener reg_listener = {.global = reg_global};

int main(void) {
    struct wl_display *dl = wl_display_connect(NULL);
    if (!dl) return 1;
    struct wl_registry *reg = wl_display_get_registry(dl);
    wl_registry_add_listener(reg, &reg_listener, NULL);
    wl_display_roundtrip(dl);
    if (!g_vkbd_name || !g_seat_name) { fprintf(stderr, "missing manager or seat\n"); return 1; }
    struct zwp_virtual_keyboard_manager_v1 *mgr = wl_registry_bind(reg, g_vkbd_name,
        &zwp_virtual_keyboard_manager_v1_interface, 1);
    struct wl_seat *seat = wl_registry_bind(reg, g_seat_name, &wl_seat_interface, 5);
    struct zwp_virtual_keyboard_v1 *vkbd =
        zwp_virtual_keyboard_manager_v1_create_virtual_keyboard(mgr, seat);
    char kmpath[] = "/tmp/vkbd-kmap-XXXXXX";
    int fd = mkstemp(kmpath);
    write(fd, KEYMAP, strlen(KEYMAP));
    zwp_virtual_keyboard_v1_keymap(vkbd, WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1, fd, strlen(KEYMAP));
    close(fd);
    usleep(2000000);
    zwp_virtual_keyboard_v1_key(vkbd, 0, 30, 1);
    zwp_virtual_keyboard_v1_key(vkbd, 0, 30, 0);
    wl_display_flush(dl);
    for (int i = 0; i < 250; i++) { wl_display_dispatch_pending(dl); usleep(20000); }
    fprintf(stderr, "vkbd_test: sent KEY_A\n");
    return 0;
}