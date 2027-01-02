/* hx-audio-agent: the only program of ours inside the audio VM image.
 *   vsock 4319: {"op":"ping"} -> {"ok":true}
 *   vsock 4310: one connection per domain stream: a header line {"stream":"NAME","fmt":"s16le","rate":48000,"ch":2}, then raw PCM. The host relay opens these
 *   connections (guests cannot reach each other over vsock) and only for domains the owner allowed to play. This program mixes up to 8 streams (sum with
 *   clipping, silence for a stream that has not delivered yet) and feeds `aplay` on the HDA codec at real time. One stream per NAME.
 *   vsock 4313: ONE recording at a time: a header line {"stream":"NAME","dir":"capture","fmt":"s16le","rate":48000,"ch":2}; then `arecord` on the codec's input writes raw PCM
 *   straight into that connection until the host closes it. Only the host opens this connection, and only after the policy ([[mic]]) and the owner said yes; the agent
 *   reads nothing from the sound card otherwise. Nothing is ever read back from the connection.
 * Static build: gcc -O2 -static -o hx-audio-agent audio-agent.c */
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#include <linux/vm_sockets.h>

#define MAXS 8
#define CHUNK 1920 /* 10 ms of 48 kHz s16 stereo */
#define BUFSZ 65536
struct stream { int fd; char name[32]; unsigned char buf[BUFSZ]; size_t len; int eof; };
static struct stream *S[MAXS];

static int listen_vsock(unsigned port) {
	int s = socket(AF_VSOCK, SOCK_STREAM, 0);
	struct sockaddr_vm a = { .svm_family = AF_VSOCK, .svm_port = port, .svm_cid = VMADDR_CID_ANY };
	if (s < 0 || bind(s, (void *)&a, sizeof a) || listen(s, 8)) { perror("listen"); exit(1); }
	return s;
}
static void ping_server(void) {
	int s = listen_vsock(4319);
	for (;;) {
		int c = accept(s, NULL, NULL);
		if (c < 0) continue;
		struct timeval tv = { 1, 0 };
		setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
		char b[128];
		if (read(c, b, sizeof b) > 0 && write(c, "{\"ok\":true}\n", 12) < 0) {}
		close(c);
	}
}
static void capture_server(void) {
	int s = listen_vsock(4313);
	for (;;) {
		int c = accept(s, NULL, NULL);
		if (c < 0) continue;
		struct timeval tv = { 2, 0 };
		setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
		char h[300]; size_t n = 0;
		while (n < sizeof h - 1) { char ch; if (read(c, &ch, 1) != 1) break; if (ch == '\n') break; h[n++] = ch; }
		h[n] = 0;
		if (!strstr(h, "\"dir\":\"capture\"") || !strstr(h, "\"s16le\"") || !strstr(h, "48000") || !strstr(h, "\"ch\":2")) { close(c); continue; }
		printf("OCCA|capture|open\n"); fflush(stdout);
		pid_t pid = fork();
		if (pid == 0) {
			dup2(c, 1); close(c); close(s);
			execl("/bin/arecord", "arecord", "-q", "-t", "raw", "-f", "S16_LE", "-r", "48000", "-c", "2", "-D", "hw:0,0", (char *)NULL);
			_exit(127);
		}
		close(c);
		if (pid > 0) { int st; waitpid(pid, &st, 0); }
		printf("OCCA|capture|closed\n"); fflush(stdout);
	}
}
static int name_ok(const char *n) {
	size_t l = strlen(n);
	if (l == 0 || l > 24) return 0;
	for (; *n; n++) if (!((*n >= 'a' && *n <= 'z') || (*n >= '0' && *n <= '9') || *n == '-')) return 0;
	return 1;
}
static void accept_stream(int ls) {
	int c = accept(ls, NULL, NULL);
	if (c < 0) return;
	struct timeval tv = { 2, 0 };
	setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
	char h[300]; size_t n = 0;
	while (n < sizeof h - 1) { char ch; if (read(c, &ch, 1) != 1) { close(c); return; } if (ch == '\n') break; h[n++] = ch; }
	h[n] = 0;
	char *p = strstr(h, "\"stream\":\""), name[32] = "";
	if (p) { p += 10; char *e = strchr(p, '"'); if (e && e - p < 30) { memcpy(name, p, e - p); name[e - p] = 0; } }
	if (!name_ok(name) || !strstr(h, "\"s16le\"") || !strstr(h, "48000") || !strstr(h, "\"ch\":2")) { close(c); return; }
	int slot = -1;
	for (int i = 0; i < MAXS; i++) { if (S[i] && !strcmp(S[i]->name, name)) { close(c); return; } if (!S[i] && slot < 0) slot = i; }
	if (slot < 0) { close(c); return; }
	struct stream *s = calloc(1, sizeof *s);
	s->fd = c; strcpy(s->name, name);
	fcntl(c, F_SETFL, O_NONBLOCK);
	S[slot] = s;
	printf("OCCA|stream|%s|open\n", name); fflush(stdout);
}
static int start_aplay(void) {
	int p[2];
	if (pipe(p)) exit(1);
	pid_t pid = fork();
	if (pid == 0) {
		dup2(p[0], 0); close(p[0]); close(p[1]);
		execl("/bin/aplay", "aplay", "-q", "-t", "raw", "-f", "S16_LE", "-r", "48000", "-c", "2", "-D", "hw:0,0", "--buffer-time=200000", (char *)NULL);
		_exit(127);
	}
	close(p[0]);
	return p[1];
}
int main(void) {
	signal(SIGPIPE, SIG_IGN);
	if (fork() == 0) ping_server();
	if (fork() == 0) capture_server();
	int ls = listen_vsock(4310);
	int out = start_aplay();
	printf("OCCA|agent|ready\n"); fflush(stdout);
	for (;;) {
		struct pollfd pf[MAXS + 1]; int map[MAXS + 1], np = 0;
		pf[np].fd = ls; pf[np].events = POLLIN; map[np++] = -1;
		for (int i = 0; i < MAXS; i++) if (S[i] && !S[i]->eof && S[i]->len < BUFSZ - 4096) { pf[np].fd = S[i]->fd; pf[np].events = POLLIN; map[np++] = i; }
		if (poll(pf, np, 0) > 0) for (int k = 0; k < np; k++) {
			if (!(pf[k].revents & (POLLIN | POLLHUP | POLLERR))) continue;
			if (map[k] < 0) { accept_stream(ls); continue; }
			struct stream *s = S[map[k]];
			ssize_t n = read(s->fd, s->buf + s->len, BUFSZ - s->len);
			if (n > 0) s->len += n; else if (n == 0 || (errno != EAGAIN && errno != EINTR)) s->eof = 1;
		}
		/* one 10 ms chunk: the write to aplay blocks when the codec buffer is full, which paces the loop at real time */
		int acc[CHUNK / 2]; memset(acc, 0, sizeof acc);
		for (int i = 0; i < MAXS; i++) {
			struct stream *s = S[i];
			if (!s) continue;
			size_t take = s->len < CHUNK ? s->len & ~3u : CHUNK;
			short *v = (short *)s->buf;
			for (size_t j = 0; j < take / 2; j++) acc[j] += v[j];
			memmove(s->buf, s->buf + take, s->len - take); s->len -= take;
			if (s->eof && s->len < 4) { printf("OCCA|stream|%s|closed\n", s->name); fflush(stdout); close(s->fd); free(s); S[i] = NULL; }
		}
		short mix[CHUNK / 2];
		for (int j = 0; j < CHUNK / 2; j++) mix[j] = acc[j] > 32767 ? 32767 : acc[j] < -32768 ? -32768 : acc[j];
		size_t off = 0;
		while (off < CHUNK) { ssize_t w = write(out, (char *)mix + off, CHUNK - off); if (w <= 0) { if (errno == EINTR) continue; printf("OCCA|aplay|gone\n"); fflush(stdout); return 1; } off += w; }
	}
}
