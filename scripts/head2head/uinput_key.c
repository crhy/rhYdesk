// uinput_key: create a virtual keyboard via /dev/uinput and press KEY_A.
#include <linux/uinput.h>
#include <stdio.h>
#include <string.h>
#include <fcntl.h>
#include <sys/ioctl.h>
#include <unistd.h>

static void emit(int fd, int type, int code, int value) {
    struct uinput_user_dev dev;
    struct input_event ev;
    memset(&ev, 0, sizeof ev);
    ev.type = type; ev.code = code; ev.value = value;
    write(fd, &ev, sizeof ev);
    (void)dev;
}

int main(int argc, char **argv) {
    int fd = open("/dev/uinput", O_WRONLY | O_NONBLOCK);
    if (fd < 0) { perror("open uinput"); return 1; }
    ioctl(fd, UI_SET_EVBIT, EV_KEY);
    for (int k = 1; k <= 255; k++) ioctl(fd, UI_SET_KEYBIT, k);
    struct uinput_user_dev ud = {0};
    snprintf(ud.name, UINPUT_MAX_NAME_SIZE, "tr-uinput-kbd");
    ud.id.bustype = BUS_USB; ud.id.vendor = 0x1; ud.id.product = 0x1;
    write(fd, &ud, sizeof ud);
    ioctl(fd, UI_DEV_CREATE);
    usleep(300000);
    emit(fd, EV_KEY, KEY_A, 1);
    emit(fd, EV_SYN, SYN_REPORT, 0);
    usleep(50000);
    emit(fd, EV_KEY, KEY_A, 0);
    emit(fd, EV_SYN, SYN_REPORT, 0);
    usleep(300000);
    fprintf(stderr, "uinput_key: sent KEY_A\n");
    close(fd);
    return 0;
}