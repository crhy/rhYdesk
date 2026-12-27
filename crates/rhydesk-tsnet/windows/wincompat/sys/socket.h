/* Compatibility header for the Windows build of the pinned libtailscale.
 *
 * libtailscale's tailscale.c includes <sys/socket.h> and <unistd.h>; mingw-w64
 * ships the second but not the first, and nothing in tailscale.c uses anything
 * from either. This one-line header stands in so the pinned source compiles
 * unchanged (task rk3m). scripts/build-tsnet.sh puts it on the cgo include path
 * for GOOS=windows.
 */
#ifndef RHYDESK_WIN_SYS_SOCKET_H
#define RHYDESK_WIN_SYS_SOCKET_H
#endif