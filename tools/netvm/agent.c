/* hx-netvm-agent: the only program of ours inside the net VM image.
 *   hx-netvm-agent serve            vsock port 4041: one JSON line in, one JSON line out. {"op":"ping"} -> {"ok":true,...}. Nothing else is answered.
 *   hx-netvm-agent push FILE        connect to the host (CID 2) port 4040 and stream FILE (a signed update bundle); print the host's one-line verdict.
 * It has no secret, takes no file name from the network and executes nothing it is sent. Static build: gcc -O2 -static -o hx-netvm-agent agent.c */
#include <errno.h>
#include <signal.h>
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

#include <sys/wait.h>
static int vsock(void) { return socket(AF_VSOCK, SOCK_STREAM, 0); }
static int push(const char *path);

/* only plain URL characters; the string is passed as ONE argv element to curl, never through a shell */
static int url_ok(const char *u) {
	if (strncmp(u, "https://", 8)) return 0;   /* the update feed is https only; the host refuses anything else too */
	if (strlen(u) > 400) return 0;
	for (; *u; u++) if (!((*u >= 'a' && *u <= 'z') || (*u >= 'A' && *u <= 'Z') || (*u >= '0' && *u <= '9') || strchr(":/.-_~%?=&+", *u))) return 0;
	return 1;
}
static int fetch_and_push(const char *url) {
	if (!url_ok(url)) return 64;
	pid_t p = fork();
	if (p == 0) { 
		/* curl verifies the server certificate: against the lab feed's own certificate when the image carries one, else the system CA bundle */
		if (access("/etc/ssl/lab-feed.pem", R_OK) == 0)
			execl("/bin/curl", "curl", "-fsS", "-m", "60", "--proto", "=https", "--cacert", "/etc/ssl/lab-feed.pem", "-o", "/tmp/bundle", url, (char *)NULL);
		else
			execl("/bin/curl", "curl", "-fsS", "-m", "60", "--proto", "=https", "-o", "/tmp/bundle", url, (char *)NULL);
		_exit(127);  }
	int st = 0; waitpid(p, &st, 0);
	if (!WIFEXITED(st) || WEXITSTATUS(st) != 0) { printf("ERR fetch failed\n"); return 3; }
	return push("/tmp/bundle");
}

static int serve(unsigned port) {
	int s = vsock();
	if (s < 0) { perror("socket"); return 1; }
	struct sockaddr_vm a = { .svm_family = AF_VSOCK, .svm_port = port, .svm_cid = VMADDR_CID_ANY };
	if (bind(s, (void *)&a, sizeof a) || listen(s, 4)) { perror("bind/listen"); return 1; }
	for (;;) {
		int c = accept(s, NULL, NULL);
		if (c < 0) continue;
		/* One child per connection: a fetch takes seconds (wget, then the push) and must not keep the host's ping (supervisor, every second) waiting,
		   or a healthy net VM is "hung". The parent only accepts. */
		pid_t k = fork();
		if (k < 0) { close(c); continue; }
		if (k > 0) { close(c); continue; }
		signal(SIGCHLD, SIG_DFL);
		close(s);
		struct timeval tv = { 2, 0 };
		setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
		char buf[256];
		ssize_t n = read(c, buf, sizeof buf - 1);
		if (n > 0) {
			buf[n] = 0;
			char *f = strstr(buf, "\"fetch\"");
			if (f) {
				char *u = strstr(buf, "\"url\":\""), url[420] = { 0 };
				if (u) { u += 7; char *e = strchr(u, '"'); if (e && e - u < 410) { memcpy(url, u, e - u); } }
				int rc = fetch_and_push(url);
				char out[64]; int l = snprintf(out, sizeof out, "{\"ok\":%s,\"rc\":%d}\n", rc == 0 ? "true" : "false", rc);
				if (write(c, out, l) < 0) { /* gone */ }
			} else if (strstr(buf, "\"ping\"")) {
				char out[128];
				int l = snprintf(out, sizeof out, "{\"ok\":true,\"up\":%ld}\n", (long)time(NULL));
				if (write(c, out, l) < 0) { /* peer went away */ }
			}
		}
		close(c);
		_exit(0);
	}
}

static void reap(int sig) { (void)sig; while (waitpid(-1, NULL, WNOHANG) > 0) {} }

static int push(const char *path) {
	int f = open(path, O_RDONLY);
	if (f < 0) { perror("open"); return 1; }
	int s = vsock();
	struct sockaddr_vm a = { .svm_family = AF_VSOCK, .svm_port = 4040, .svm_cid = VMADDR_CID_HOST };
	if (connect(s, (void *)&a, sizeof a)) { perror("connect"); return 1; }
	char buf[65536];
	ssize_t n;
	while ((n = read(f, buf, sizeof buf)) > 0) {
		for (ssize_t off = 0; off < n;) {
			ssize_t w = write(s, buf + off, n - off);
			if (w <= 0) { perror("write"); goto verdict; }
			off += w;
		}
	}
verdict:;
	char v[256] = { 0 };
	struct timeval tv = { 30, 0 };
	setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
	ssize_t r = read(s, v, sizeof v - 1);
	printf("%s", r > 0 ? v : "no verdict\n");
	return r > 0 && strncmp(v, "OK", 2) == 0 ? 0 : 2;
}

/* probe PORT: can this guest open a vsock connection to the HOST on PORT? (the hostile-net-VM test asks for every port the host must not offer) */
static int probe(unsigned port) {
	int s = vsock();
	struct sockaddr_vm a = { .svm_family = AF_VSOCK, .svm_port = port, .svm_cid = VMADDR_CID_HOST };
	struct timeval tv = { 3, 0 };
	setsockopt(s, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
	int rc = connect(s, (void *)&a, sizeof a);
	printf("OCC2|vsock-probe|%u %s\n", port, rc == 0 ? "CONNECTED" : strerror(errno));
	close(s);
	return 0;
}

int main(int argc, char **argv) {
	/* The host closes the connection as soon as it refuses a bundle (bad signature, replay), while we may still be writing it: that is EPIPE, and the
	   default SIGPIPE would kill this agent, reset the host's request and look like a dead net VM (found in CI run 65657: three "refused" checks
	   passed on "Connection reset by peer"). A refusal is an answer, not a crash. */
	signal(SIGPIPE, SIG_IGN);
	signal(SIGCHLD, reap);
	if (argc >= 3 && !strcmp(argv[1], "probe")) return probe(atoi(argv[2]));
	if (argc >= 2 && !strcmp(argv[1], "serve")) return serve(argc > 2 ? atoi(argv[2]) : 4041);
	if (argc >= 3 && !strcmp(argv[1], "push")) return push(argv[2]);
	fprintf(stderr, "usage: hx-netvm-agent serve [port] | push FILE\n");
	return 64;
}
