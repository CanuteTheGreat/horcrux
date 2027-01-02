/* hx-usb-domain: the domain's side of a forwarded USB device. It LISTENS on vsock port 4322 and takes a connection only from the host (CID 2): a domain cannot
 * start a forwarding, it can only receive one the host made. One line in, one line out, then the connection is the device's data stream:
 *   host -> "HXD1 <devid> <speed>\n"     devid = busnum<<16|devnum of the device in the USB VM, speed = kernel enum usb_device_speed (1 low, 2 full, 3 high, 5 super, 6 super+)
 *   us   -> "OK\n"                       then the socket is handed to the kernel's vhci_hcd (`attach`: port sockfd devid speed) and this program never touches it again
 *        -> "NO <reason>\n" and close    when it cannot (no free port, no vhci_hcd in this kernel, bad header)
 * The bytes after that are the kernel's USB/IP URB stream between this domain's vhci_hcd and the stub in the USB VM; the host only copies them. */
#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <unistd.h>
#include <linux/vm_sockets.h>

#define VHCI "/sys/devices/platform/vhci_hcd.0"
#define PORT 4322

static int wr(const char *path, const char *v) {
	int f = open(path, O_WRONLY);
	if (f < 0) return -1;
	ssize_t n = write(f, v, strlen(v));
	int e = errno;
	close(f);
	if (n < 0) { errno = e; return -1; }
	return 0;
}
/* a free vhci port of the right hub (high-speed hub for speed <= 3, super-speed hub for 5 and up) */
static int free_port(int speed) {
	FILE *f = fopen(VHCI "/status", "r");
	if (!f) return -1;
	char line[256];
	int found = -1;
	const char *want = speed >= 5 ? "ss" : "hs";
	if (!fgets(line, sizeof line, f)) { fclose(f); return -1; } /* header */
	while (fgets(line, sizeof line, f)) {
		char hub[8]; int port, sta;
		if (sscanf(line, "%7s %d %d", hub, &port, &sta) == 3 && !strcmp(hub, want) && sta == 4) { found = port; break; }
	}
	fclose(f);
	return found;
}
/* read the header one byte at a time: nothing after the newline may be consumed (it belongs to the kernel) */
static int read_line(int c, char *b, size_t cap) {
	size_t n = 0;
	while (n + 1 < cap) {
		char ch;
		ssize_t r = read(c, &ch, 1);
		if (r != 1) return -1;
		if (ch == '\n') { b[n] = 0; return 0; }
		b[n++] = ch;
	}
	return -1;
}
static void no(int c, const char *why) { char b[96]; int l = snprintf(b, sizeof b, "NO %s\n", why); if (write(c, b, l) < 0) {} }

static void handle(int c) {
	char line[96];
	if (read_line(c, line, sizeof line)) return;
	unsigned long devid = 0; int speed = 0; char x = 0;
	if (strncmp(line, "HXD1 ", 5) || sscanf(line + 5, "%lu %d%c", &devid, &speed, &x) != 2 || devid == 0 || devid > 0x7fffffffUL || !(speed == 1 || speed == 2 || speed == 3 || speed == 5 || speed == 6)) { no(c, "bad header"); return; }
	if (access(VHCI, F_OK)) { no(c, "this kernel has no vhci_hcd"); return; }
	int port = free_port(speed);
	if (port < 0) { no(c, "no free virtual USB port"); return; }
	if (write(c, "OK\n", 3) != 3) return;
	char v[96];
	snprintf(v, sizeof v, "%d %d %lu %d", port, c, devid, speed);
	if (wr(VHCI "/attach", v)) { fprintf(stderr, "OCCD|usb|attach failed: %s\n", strerror(errno)); return; }
	fprintf(stderr, "OCCD|usb|attached port=%d devid=%lu speed=%d\n", port, devid, speed);
}

int main(void) {
	int s = socket(AF_VSOCK, SOCK_STREAM, 0);
	struct sockaddr_vm a = { .svm_family = AF_VSOCK, .svm_port = PORT, .svm_cid = VMADDR_CID_ANY };
	if (s < 0 || bind(s, (void *)&a, sizeof a) || listen(s, 2)) { perror("bind/listen"); return 1; }
	for (;;) {
		struct sockaddr_vm peer; socklen_t pl = sizeof peer;
		int c = accept(s, (void *)&peer, &pl);
		if (c < 0) continue;
		if (pl >= sizeof peer && peer.svm_cid == VMADDR_CID_HOST) {
			struct timeval tv = { 5, 0 };
			setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
			handle(c);
		}
		close(c);
	}
}
