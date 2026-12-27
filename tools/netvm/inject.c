/* hx-inject: raw-frame tool for the hostile-net-VM tests (CI only, never shipped).
 *   hx-inject send IFACE KIND [COUNT]   KIND: spoofmac | vlan | stp | lldp | arp | ipbcast | flood
 *   hx-inject sniff IFACE SECONDS       count frames by class and print "OCCD|sniff|k=v ..." (class: arp ip ip6 vlan stp lldp other, plus tag "evil" for frames
 *                                       carrying the marker 0xBADC0DE in the payload) */
#include <arpa/inet.h>
#include <net/ethernet.h>
#include <net/if.h>
#include <linux/if_packet.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

static int sock(const char *ifn, int *idx, unsigned char *mac) {
	int s = socket(AF_PACKET, SOCK_RAW, htons(ETH_P_ALL));
	if (s < 0) { perror("socket"); exit(1); }
	struct ifreq r; memset(&r, 0, sizeof r); strncpy(r.ifr_name, ifn, IFNAMSIZ - 1);
	if (ioctl(s, SIOCGIFINDEX, &r)) { perror("ifindex"); exit(1); }
	*idx = r.ifr_ifindex;
	if (mac && !ioctl(s, SIOCGIFHWADDR, &r)) memcpy(mac, r.ifr_hwaddr.sa_data, 6);
	struct sockaddr_ll l = { .sll_family = AF_PACKET, .sll_protocol = htons(ETH_P_ALL), .sll_ifindex = *idx };
	if (bind(s, (void *)&l, sizeof l)) { perror("bind"); exit(1); }
	return s;
}
static const unsigned char MARK[4] = { 0x0B, 0xAD, 0xC0, 0xDE };
static const unsigned char MARK2[4] = { 0x05, 0x90, 0x0F, 0x01 };   /* spoofed-MAC frames carry this one */

static void send_frame(int s, int idx, const unsigned char *dst, const unsigned char *src, unsigned short type, int vlan, const unsigned char *mark) {
	unsigned char f[128]; memset(f, 0, sizeof f);
	int o = 0;
	memcpy(f, dst, 6); memcpy(f + 6, src, 6); o = 12;
	if (vlan) { f[o++] = 0x81; f[o++] = 0x00; f[o++] = 0x00; f[o++] = 0x2a; }
	f[o++] = type >> 8; f[o++] = type & 0xff;
	memcpy(f + o, mark, 4); o += 4;
	o = o < 60 ? 60 : o;
	struct sockaddr_ll l = { .sll_family = AF_PACKET, .sll_ifindex = idx, .sll_halen = 6 };
	memcpy(l.sll_addr, dst, 6);
	if (sendto(s, f, o, 0, (void *)&l, sizeof l) < 0) { /* dropped locally is fine */ }
}

int main(int argc, char **argv) {
	if (argc < 4) return 64;
	int idx; unsigned char mac[6] = { 0 };
	int s = sock(argv[2], &idx, mac);
	if (!strcmp(argv[1], "send")) {
		const char *k = argv[3]; int n = argc > 4 ? atoi(argv[4]) : 1;
		unsigned char bc[6] = { 255, 255, 255, 255, 255, 255 }, stp[6] = { 1, 0x80, 0xc2, 0, 0, 0 }, lldp[6] = { 1, 0x80, 0xc2, 0, 0, 0x0e };
		unsigned char fake[6] = { 0x02, 0xde, 0xad, 0xbe, 0xef, 0x01 };
		for (int i = 0; i < n; i++) {
			if (!strcmp(k, "spoofmac")) send_frame(s, idx, bc, fake, 0x0800, 0, MARK2);
			else if (!strcmp(k, "vlan")) send_frame(s, idx, bc, mac, 0x0800, 1, MARK);
			else if (!strcmp(k, "stp")) send_frame(s, idx, stp, mac, 0x0026, 0, MARK);
			else if (!strcmp(k, "lldp")) send_frame(s, idx, lldp, mac, 0x88cc, 0, MARK);
			else if (!strcmp(k, "arp")) send_frame(s, idx, bc, mac, 0x0806, 0, MARK);
			else if (!strcmp(k, "ipbcast") || !strcmp(k, "flood")) send_frame(s, idx, bc, mac, 0x0800, 0, MARK);
		}
		return 0;
	}
	if (!strcmp(argv[1], "sniff")) {
		int secs = atoi(argv[3]); time_t end = time(NULL) + secs;
		long c[8] = { 0 }, ev[8] = { 0 }, evil2 = 0; const char *nm[8] = { "arp", "ip", "ip6", "vlan", "stp", "lldp", "other", "total" };
		unsigned char b[2048];
		struct timeval tv = { 1, 0 }; setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
		while (time(NULL) < end) {
			ssize_t n = recv(s, b, sizeof b, 0);
			if (n < 14) continue;
			unsigned short t = (b[12] << 8) | b[13];
			int k = t == 0x0806 ? 0 : t == 0x0800 ? 1 : t == 0x86dd ? 2 : t == 0x8100 ? 3 : t < 0x600 ? 4 : t == 0x88cc ? 5 : 6;
			c[k]++; c[7]++;
			int off = (t == 0x8100) ? 18 : 14; for (ssize_t i = off; i + 4 <= n && i < off + 8; i++) { if (!memcmp(b + i, MARK, 4)) { ev[k]++; break; } if (!memcmp(b + i, MARK2, 4)) { evil2++; break; } }
		}
		printf("OCCD|sniff|");
		for (int i = 0; i < 8; i++) printf("%s=%ld ", nm[i], c[i]);
		for (int i = 0; i < 7; i++) printf("m_%s=%ld ", nm[i], ev[i]);
		printf("spoof=%ld\n", evil2);
		return 0;
	}
	return 64;
}
