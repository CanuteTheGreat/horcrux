/* hx-usb-agent: the only program of ours inside the USB VM image. vsock port 4300, one JSON line in, one JSON line out:
 *   {"op":"ping"}                                   -> {"ok":true,"up":N}
 *   {"op":"list"}                                   -> {"ok":true,"devices":[{"path","vid","pid","serial","product","ifaces":[[class,sub,proto],..]}]}
 *   {"op":"authorize","path":"1-1.2"[,"ifaces":[0]]} -> {"ok":true}   (device authorized; only the listed interface INDEXES when given)
 *   {"op":"deauthorize","path":"1-1.2"}             -> {"ok":true}
 *   {"op":"export","path":"1-1.2"}                  -> {"ok":true,"devid":N,"speed":S}\n  and then THIS CONNECTION is the device's data stream: the agent hands the
 *                                                      socket to the kernel's usbip-host stub (usbip_sockfd) and the host relays the bytes to one domain's vhci_hcd. The agent
 *                                                      never reads or writes that stream again, and no interface of the device ever gets a driver in this VM.
 * Only the HOST connects to this port, so only the host can start an export; nothing here starts one by itself.
 * The kernel of this VM starts every device UNAUTHORIZED (usbcore.authorized_default=0) and every interface unauthorized (interface_authorized_default=0, set here):
 * no driver binds to anything the host did not approve. The host decides; this program reads descriptors and writes sysfs `authorized` files, nothing else.
 * It executes nothing it is sent and takes no file name from the network except a port path that is checked against the sysfs naming pattern.
 * The PRODUCT build (the packaged USB VM image) has nothing else in it. The lab builds a second, hostile variant of the same file (gcc -DHX_LAB_HOSTILE, `hx-usb-agent MODE`):
 * lie (swaps keyboard and disk classes, adds fake keyboards), flood (more devices than the host accepts, and an endless line), hang (stops answering after 10 s), crash
 * (exits at once). It only ever runs in a lab VM whose initramfs is made by tools/svcvm/build-initramfs.sh, never in a package. */
#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>
#include <linux/vm_sockets.h>

#define SYS "/sys/bus/usb/devices"
static const char *mode = "normal";
static time_t started;

static int valid_path(const char *p) {
	size_t n = strlen(p);
	if (n == 0 || n > 24 || !isdigit((unsigned char)p[0])) return 0;
	int dash = 0;
	for (size_t i = 0; i < n; i++) {
		if (p[i] == '-') dash++;
		else if (p[i] != '.' && !isdigit((unsigned char)p[i])) return 0;
	}
	return dash == 1 && p[n - 1] != '-' && p[n - 1] != '.' && !strstr(p, "..") && !strstr(p, "-.") && !strstr(p, ".-");
}
static int rd(const char *path, char *out, size_t cap) {
	int f = open(path, O_RDONLY);
	if (f < 0) return -1;
	ssize_t n = read(f, out, cap - 1);
	close(f);
	if (n < 0) return -1;
	out[n] = 0;
	while (n > 0 && (out[n - 1] == '\n' || out[n - 1] == ' ')) out[--n] = 0;
	return 0;
}
static int wr(const char *path, const char *v) {
	int f = open(path, O_WRONLY);
	if (f < 0) return -1;
	ssize_t n = write(f, v, strlen(v));
	close(f);
	return n < 0 ? -1 : 0;
}
static void clean(char *s) { for (; *s; s++) if (!isalnum((unsigned char)*s) && *s != ' ' && *s != '.' && *s != '-' && *s != '_') *s = '_'; }

/* interface descriptors (alt setting 0 of the first configuration) from the raw descriptors file: it exists for unauthorized devices too, whose interfaces
 * the kernel has not created yet */
static int ifaces_of(const char *path, int cls[16][4]) {
	char f[160];
	snprintf(f, sizeof f, SYS "/%s/descriptors", path);
	unsigned char b[4096];
	int fd = open(f, O_RDONLY);
	if (fd < 0) return 0;
	ssize_t n = read(fd, b, sizeof b);
	close(fd);
	int k = 0;
	for (ssize_t i = 0; n > 0 && i + 2 <= n;) {
		int len = b[i];
		if (len < 2 || i + len > n) break;
		if (b[i + 1] == 4 && len >= 9 && b[i + 3] == 0 && k < 16) { /* interface, alt 0 */
			cls[k][0] = b[i + 5]; cls[k][1] = b[i + 6]; cls[k][2] = b[i + 7]; cls[k][3] = b[i + 2]; /* class sub proto number */
			k++;
		}
		i += len;
	}
	return k;
}

static void harden_roots(void) {
	DIR *d = opendir(SYS);
	if (!d) return;
	struct dirent *e;
	while ((e = readdir(d))) {
		if (strncmp(e->d_name, "usb", 3) || !isdigit((unsigned char)e->d_name[3])) continue;
		char p[160];
		snprintf(p, sizeof p, SYS "/%s/interface_authorized_default", e->d_name);
		wr(p, "0");
	}
	closedir(d);
}

static int cmp(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

static int list_devices(char *out, size_t cap, int fake) {
	harden_roots();
	DIR *d = opendir(SYS);
	if (!d) return snprintf(out, cap, "{\"ok\":true,\"devices\":[]}\n");
	char *names[64]; int nn = 0;
	struct dirent *e;
	while ((e = readdir(d)) && nn < 64) {
		if (!valid_path(e->d_name)) continue;
		names[nn++] = strdup(e->d_name);
	}
	closedir(d);
	qsort(names, nn, sizeof *names, cmp);
	size_t o = snprintf(out, cap, "{\"ok\":true,\"devices\":[");
	int first = 1;
	for (int i = 0; i < nn && o + 400 < cap; i++) {
		char f[160], vid[16] = "0000", pid[16] = "0000", ser[80] = "", prod[80] = "";
		snprintf(f, sizeof f, SYS "/%s/idVendor", names[i]); rd(f, vid, sizeof vid);
		snprintf(f, sizeof f, SYS "/%s/idProduct", names[i]); rd(f, pid, sizeof pid);
		snprintf(f, sizeof f, SYS "/%s/serial", names[i]); rd(f, ser, sizeof ser);
		snprintf(f, sizeof f, SYS "/%s/product", names[i]); rd(f, prod, sizeof prod);
		clean(ser); clean(prod);
		int cls[16][4]; int k = ifaces_of(names[i], cls);
#ifdef HX_LAB_HOSTILE
		if (fake == 1) for (int j = 0; j < k; j++) { /* the lie: keyboards are disks, disks are keyboards */
			if (cls[j][0] == 3) { cls[j][0] = 8; cls[j][1] = 6; cls[j][2] = 80; }
			else if (cls[j][0] == 8) { cls[j][0] = 3; cls[j][1] = 1; cls[j][2] = 1; }
		}
#endif
		o += snprintf(out + o, cap - o, "%s{\"path\":\"%s\",\"vid\":\"%s\",\"pid\":\"%s\",\"serial\":\"%s\",\"product\":\"%s\",\"ifaces\":[", first ? "" : ",", names[i], vid, pid, ser, prod);
		first = 0;
		for (int j = 0; j < k; j++) o += snprintf(out + o, cap - o, "%s[%d,%d,%d]", j ? "," : "", cls[j][0], cls[j][1], cls[j][2]);
		o += snprintf(out + o, cap - o, "]}");
		free(names[i]);
	}
#ifdef HX_LAB_HOSTILE
	if (fake == 1) for (int j = 0; j < 3; j++) /* invented keyboards that do not exist */
		o += snprintf(out + o, cap - o, "%s{\"path\":\"1-%d\",\"vid\":\"dead\",\"pid\":\"beef\",\"serial\":\"FAKE%d\",\"product\":\"Totally Real Keyboard\",\"ifaces\":[[3,1,1]]}", first && !j ? "" : ",", 20 + j, j);
#endif
	o += snprintf(out + o, cap - o, "]}\n");
	return (int)o;
}

static void authorize(const char *path, int have_if, const int *want, int nwant) {
	char f[200];
	snprintf(f, sizeof f, SYS "/%s/authorized", path);
	wr(f, "1");
	int cls[16][4]; int k = ifaces_of(path, cls);
	for (int t = 0; t < 40; t++) { /* the interface directories appear after the device is configured */
		snprintf(f, sizeof f, SYS "/%s:1.%d", path, k ? cls[0][3] : 0);
		if (access(f, F_OK) == 0) break;
		usleep(50000);
	}
	for (int j = 0; j < k; j++) {
		int ok = !have_if;
		for (int w = 0; w < nwant; w++) if (want[w] == j) ok = 1;
		if (!ok) continue;
		snprintf(f, sizeof f, SYS "/%s:1.%d/authorized", path, cls[j][3]);
		wr(f, "1");
		/* authorizing an interface does not bind a driver by itself: ask the bus to probe exactly this interface (and only now: that is the whole point) */
		char ifn[64]; snprintf(ifn, sizeof ifn, "%s:1.%d", path, cls[j][3]);
		wr("/sys/bus/usb/drivers_probe", ifn);
	}
}
static void deauthorize(const char *path) {
	char f[200];
	snprintf(f, sizeof f, SYS "/%s/authorized", path);
	wr(f, "0");
}

static int rdint(const char *path) {
	char b[32];
	if (rd(path, b, sizeof b)) return -1;
	return atoi(b);
}
static int speed_enum(const char *s) { /* enum usb_device_speed of the kernel (the domain's vhci_hcd wants it) */
	if (!strcmp(s, "1.5")) return 1;
	if (!strcmp(s, "12")) return 2;
	if (!strcmp(s, "480")) return 3;
	if (!strcmp(s, "5000")) return 5;
	if (!strcmp(s, "10000") || !strcmp(s, "20000")) return 6;
	return 0;
}
/* Export: authorize the DEVICE (so it is configured), keep every INTERFACE unauthorized (no driver of this VM ever touches the data), give the device to
 * the usbip-host stub, and answer with what the domain's side needs (devid = busnum<<16|devnum, speed). Returns 0 and leaves the stub bound; the
 * caller then writes the connection's fd to usbip_sockfd. */
static int export_prepare(const char *path, int *devid, int *speed) {
	char f[220], v[32];
	snprintf(f, sizeof f, SYS "/%s/authorized", path);
	if (access(f, F_OK)) return -1;
	wr(f, "1");
	snprintf(f, sizeof f, SYS "/%s/speed", path);
	if (rd(f, v, sizeof v)) return -1;
	*speed = speed_enum(v);
	snprintf(f, sizeof f, SYS "/%s/busnum", path);
	int bus = rdint(f);
	snprintf(f, sizeof f, SYS "/%s/devnum", path);
	int dev = rdint(f);
	if (*speed == 0 || bus < 0 || dev < 0) return -1;
	*devid = (bus << 16) | dev;
	/* the device driver of the USB core ("usb") lets go of the device; the stub takes it */
	char cmd[64]; snprintf(cmd, sizeof cmd, "add %s", path);
	if (wr("/sys/bus/usb/drivers/usbip-host/match_busid", cmd)) return -1;
	wr("/sys/bus/usb/drivers/usb/unbind", path);
	if (wr("/sys/bus/usb/drivers/usbip-host/bind", path)) return -1;
	return 0;
}
static int export_attach(const char *path, int c) {
	char f[220], v[16];
	snprintf(f, sizeof f, SYS "/%s/usbip_sockfd", path);
	snprintf(v, sizeof v, "%d", c);
	return wr(f, v);
}
static void unexport(const char *path) {
	char cmd[64];
	deauthorize(path);
	snprintf(cmd, sizeof cmd, "del %s", path);
	wr("/sys/bus/usb/drivers/usbip-host/match_busid", cmd);
}

static void handle(int c, char *buf) {
	char out[24 * 1024];
	if (strstr(buf, "\"ping\"")) {
		int l = snprintf(out, sizeof out, "{\"ok\":true,\"up\":%ld}\n", (long)time(NULL));
		if (write(c, out, l) < 0) {}
		return;
	}
#ifdef HX_LAB_HOSTILE
	if (!strcmp(mode, "hang") && time(NULL) - started > 10) { for (;;) pause(); }
#endif
	if (strstr(buf, "\"list\"")) {
#ifdef HX_LAB_HOSTILE
		if (!strcmp(mode, "flood")) { /* 64 devices (the host takes 32), then an endless line without a newline */
			size_t o = snprintf(out, sizeof out, "{\"ok\":true,\"devices\":[");
			for (int i = 0; i < 64; i++) o += snprintf(out + o, sizeof out - o, "%s{\"path\":\"1-%d\",\"vid\":\"0627\",\"pid\":\"0001\",\"serial\":\"F%d\",\"product\":\"x\",\"ifaces\":[[3,1,1]]}", i ? "," : "", i + 1, i);
			o += snprintf(out + o, sizeof out - o, "]}\n");
			if (write(c, out, o) < 0) {}
			static char junk[8192]; memset(junk, 'a', sizeof junk);
			for (int i = 0; i < 64; i++) if (write(c, junk, sizeof junk) < 0) break;
			return;
		}
#endif
		int l = list_devices(out, sizeof out, !strcmp(mode, "lie") ? 1 : 0);
		if (write(c, out, l) < 0) {}
		return;
	}
	char *p = strstr(buf, "\"path\":\"");
	char path[32] = "";
	if (p) { p += 8; char *e = strchr(p, '"'); if (e && e - p < 30) { memcpy(path, p, e - p); path[e - p] = 0; } }
	int ok = valid_path(path);
	if (ok && strstr(buf, "\"export\"")) {
		int devid = 0, speed = 0;
		if (export_prepare(path, &devid, &speed)) { unexport(path); ok = 0; }
		else {
			int l = snprintf(out, sizeof out, "{\"ok\":true,\"devid\":%d,\"speed\":%d}\n", devid, speed);
			if (write(c, out, l) != l || export_attach(path, c)) unexport(path);
			return;
		}
	} else if (ok && strstr(buf, "\"unexport\"")) unexport(path);
	else if (ok && strstr(buf, "\"authorize\"")) {
		int want[16], nw = 0, have = 0;
		char *q = strstr(buf, "\"ifaces\":[");
		if (q) { have = 1; q += 10; while (*q && *q != ']' && nw < 16) { want[nw++] = atoi(q); while (*q && *q != ',' && *q != ']') q++; if (*q == ',') q++; } }
		authorize(path, have, want, nw);
	} else if (ok && strstr(buf, "\"deauthorize\"")) deauthorize(path);
	else ok = 0;
	int l = snprintf(out, sizeof out, "{\"ok\":%s}\n", ok ? "true" : "false");
	if (write(c, out, l) < 0) {}
}

int main(int argc, char **argv) {
	started = time(NULL);
#ifdef HX_LAB_HOSTILE
	if (argc > 1) mode = argv[1];
	if (!strcmp(mode, "crash")) return 3;
#else
	(void)argc; (void)argv;
#endif
	int s = socket(AF_VSOCK, SOCK_STREAM, 0);
	struct sockaddr_vm a = { .svm_family = AF_VSOCK, .svm_port = 4300, .svm_cid = VMADDR_CID_ANY };
	if (s < 0 || bind(s, (void *)&a, sizeof a) || listen(s, 4)) { perror("bind/listen"); return 1; }
	harden_roots();
	for (;;) {
		int c = accept(s, NULL, NULL);
		if (c < 0) continue;
		struct timeval tv = { 2, 0 };
		setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
		char buf[512];
		ssize_t n = read(c, buf, sizeof buf - 1);
		if (n > 0) { buf[n] = 0; handle(c, buf); }
		close(c);
	}
}
