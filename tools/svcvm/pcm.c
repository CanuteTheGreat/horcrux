/* hx-pcm: the sound source of a lab domain. hx-pcm FREQ SECONDS [PORT]: connect to the HOST (CID 2) on the playback port (default 4311), send the stream header
 * and a sine of FREQ Hz as s16le 48 kHz stereo, paced at real time. Prints one `OCCD|pcm|...` line with what it sent and how it ended.
 * hx-pcm probe PORT: connect to the host on PORT and say whether the host closes the connection at once (a refused service) or keeps it open.
 * hx-pcm mic SECS: ask the host to RECORD (port 4312, the same header): count the bytes that arrive for up to SECS seconds and say how it ended
 *   (`OCCD|mic|bytes=N end=closed|timeout`). A refused request ends at once with bytes=0.
 * Static build: gcc -O2 -static -o hx-pcm pcm.c -lm */
#include <errno.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>
#include <poll.h>
#include <linux/vm_sockets.h>

static int conn(unsigned port) {
	int s = socket(AF_VSOCK, SOCK_STREAM, 0);
	struct sockaddr_vm a = { .svm_family = AF_VSOCK, .svm_port = port, .svm_cid = VMADDR_CID_HOST };
	struct timeval tv = { 5, 0 };
	setsockopt(s, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
	if (connect(s, (void *)&a, sizeof a)) { printf("OCCD|pcm|connect-failed %s\n", strerror(errno)); return -1; }
	return s;
}
int main(int argc, char **argv) {
	if (argc >= 3 && !strcmp(argv[1], "probe")) {
		int s = conn(atoi(argv[2]));
		if (s < 0) return 1;
		struct pollfd p = { s, POLLIN, 0 };
		int r = poll(&p, 1, 3000);
		char b[8]; ssize_t n = r > 0 ? read(s, b, sizeof b) : -2;
		printf("OCCD|probe|%s port %s\n", n == 0 ? "closed-by-host" : n < 0 && r > 0 ? "reset-by-host" : "kept-open", argv[2]);
		return 0;
	}
	if (argc >= 3 && !strcmp(argv[1], "mic")) {
		int s = conn(4312);
		if (s < 0) return 1;
		const char *h = "{\"fmt\":\"s16le\",\"rate\":48000,\"ch\":2}\n";
		if (write(s, h, strlen(h)) < 0) { printf("OCCD|mic|header-failed\n"); return 1; }
		long bytes = 0; int end = 0; time_t t0 = time(NULL); int secs = atoi(argv[2]);
		while (time(NULL) - t0 < secs) {
			struct pollfd p = { s, POLLIN, 0 };
			int r = poll(&p, 1, 500);
			if (r > 0) { char b[4096]; ssize_t n = read(s, b, sizeof b); if (n <= 0) { end = 1; break; } bytes += n; }
		}
		printf("OCCD|mic|bytes=%ld end=%s after=%lds\n", bytes, end ? "closed" : "timeout", (long)(time(NULL) - t0));
		return 0;
	}
	if (argc < 3) return 64;
	double f = atof(argv[1]); int secs = atoi(argv[2]); unsigned port = argc > 3 ? atoi(argv[3]) : 4311;
	int s = conn(port);
	if (s < 0) return 1;
	const char *h = "{\"fmt\":\"s16le\",\"rate\":48000,\"ch\":2}\n";
	if (write(s, h, strlen(h)) < 0) { printf("OCCD|pcm|header-failed\n"); return 1; }
	long sent = 0; double ph = 0, dph = 2 * M_PI * f / 48000.0;
	struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t);
	int fail = 0;
	for (int i = 0; i < secs * 100 && !fail; i++) {
		short buf[960];
		for (int j = 0; j < 480; j++) { short v = (short)(sin(ph) * 12000); ph += dph; buf[2 * j] = buf[2 * j + 1] = v; }
		for (size_t off = 0; off < sizeof buf;) { ssize_t w = write(s, (char *)buf + off, sizeof buf - off); if (w <= 0) { fail = 1; break; } off += w; sent += w; }
		t.tv_nsec += 10000000; if (t.tv_nsec >= 1000000000) { t.tv_nsec -= 1000000000; t.tv_sec++; }
		clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &t, NULL);
	}
	printf("OCCD|pcm|f=%.0f sent=%ld %s\n", f, sent, fail ? "stream-ended-early" : "done");
	close(s);
	return 0;
}
