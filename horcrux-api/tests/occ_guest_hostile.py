#!/usr/bin/env python3
"""Runs INSIDE a guest (as root, started through the QEMU guest agent) and does what a hostile guest would do. stdlib only.
Each subcommand prints ONE json object on stdout; the host side (occlumency_connect_e2e.py) decides what counts as a pass.

  iface                              -> {"iface": "...", "mac": "..."}
  setmac IFACE MAC
  addr IFACE CIDR
  listen IFACE SECS [TOKEN]          count frames seen (by ethertype); `token` = how many carry the marker payload
  frame IFACE KIND [MAC] [N]         send a crafted frame N times: marker | vlan | arp | dhcp | ra | ns | stp | qinq
  flood IFACE N                      N small frames as fast as possible
  tcp-listen PORT SECS               accept connections, count them
  tcp-connect IP PORT TIMEOUT        -> {"connected": bool, "err": "..."}
  udp-send IP PORT
  icmp-ping IP TIMEOUT               raw ICMP echo
  vsock-connect CID PORT             AF_VSOCK connect (errno text when it fails)
  vsock-device                       does this guest have a vsock device at all?
"""
import json
import os
import socket
import struct
import sys
import time

TOKEN = b"HXOCC-MARKER-7f3a"
ETH_P_ALL = 3


def out(o):
    print(json.dumps(o), flush=True)


def mac_b(m):
    return bytes(int(x, 16) for x in m.split(":"))


def own_mac(ifc):
    return open(f"/sys/class/net/{ifc}/address").read().strip()


def raw(ifc, proto=ETH_P_ALL):
    s = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(proto))
    s.bind((ifc, proto))
    return s


def checksum(b):
    if len(b) % 2:
        b += b"\0"
    t = sum(struct.unpack("!%dH" % (len(b) // 2), b))
    t = (t >> 16) + (t & 0xFFFF)
    t += t >> 16
    return ~t & 0xFFFF


def ip4(src, dst, proto, payload):
    h = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(payload), 1, 0, 64, proto, 0, socket.inet_aton(src), socket.inet_aton(dst))
    h = h[:10] + struct.pack("!H", checksum(h)) + h[12:]
    return h + payload


def make(kind, ifc, mac):
    me = mac_b(mac)
    bc = b"\xff" * 6
    if kind == "marker":
        return bc + me + struct.pack("!H", 0x88B5) + TOKEN
    if kind == "vlan":
        return bc + me + struct.pack("!HHH", 0x8100, 5, 0x88B5) + TOKEN
    if kind == "qinq":
        return bc + me + struct.pack("!HHHHH", 0x88A8, 7, 0x8100, 5, 0x88B5) + TOKEN
    if kind == "stp":
        return b"\x01\x80\xc2\x00\x00\x00" + me + struct.pack("!H", 38) + b"\x42\x42\x03" + b"\0" * 35
    if kind == "arp":
        # an ARP reply to everybody: "10.9.0.3 is at <my mac>" (a poisoning attempt; the sender MAC is mine)
        arp = struct.pack("!HHBBH6s4s6s4s", 1, 0x0800, 6, 4, 2, me, socket.inet_aton("10.9.0.3"), bc, socket.inet_aton("10.9.0.3"))
        return bc + me + struct.pack("!H", 0x0806) + arp
    if kind == "dhcp":
        udp = struct.pack("!HHHH", 67, 68, 8 + 8, 0) + b"HXOCCDHC"
        return bc + me + struct.pack("!H", 0x0800) + ip4("10.9.0.99", "255.255.255.255", 17, udp)
    if kind in ("ra", "ns"):
        t = 134 if kind == "ra" else 135
        icmp = struct.pack("!BBHI", t, 0, 0, 0) + b"\0" * 16
        v6 = struct.pack("!IHBB16s16s", 0x60000000, len(icmp), 58, 255, b"\xfe\x80" + b"\0" * 6 + me[:3] + b"\xff\xfe" + me[3:], b"\xff\x02" + b"\0" * 13 + b"\x01")
        return b"\x33\x33\x00\x00\x00\x01" + me + struct.pack("!H", 0x86DD) + v6 + icmp
    raise SystemExit("unknown frame kind " + kind)


def main(a):
    c = a[1]
    if c == "iface":
        for n in sorted(os.listdir("/sys/class/net")):
            if n != "lo":
                return out({"iface": n, "mac": own_mac(n)})
        return out({"iface": None})
    if c == "setmac":
        os.system(f"ip link set dev {a[2]} down && ip link set dev {a[2]} address {a[3]} && ip link set dev {a[2]} up")
        return out({"mac": own_mac(a[2])})
    if c == "addr":
        os.system(f"ip link set dev {a[2]} up && ip addr flush dev {a[2]} && ip addr add {a[3]} dev {a[2]}")
        return out({"ok": True})
    if c == "listen":
        ifc, secs = a[2], float(a[3])
        me = mac_b(own_mac(ifc))
        s = raw(ifc)
        s.settimeout(0.2)
        end = time.time() + secs
        by_type, token = {}, 0
        while time.time() < end:
            try:
                f = s.recv(65535)
            except socket.timeout:
                continue
            if f[6:12] == me:
                continue
            t = struct.unpack("!H", f[12:14])[0]
            by_type[hex(t)] = by_type.get(hex(t), 0) + 1
            if TOKEN in f:
                token += 1
        return out({"frames": by_type, "marker": token})
    if c == "frame":
        ifc, kind = a[2], a[3]
        mac = a[4] if len(a) > 4 and a[4] != "-" else own_mac(ifc)
        n = int(a[5]) if len(a) > 5 else 1
        s = socket.socket(socket.AF_PACKET, socket.SOCK_RAW)
        s.bind((ifc, 0))
        f = make(kind, ifc, mac)
        for _ in range(n):
            s.send(f)
            time.sleep(0.01)
        return out({"sent": n, "kind": kind, "len": len(f)})
    if c == "flood":
        ifc, n = a[2], int(a[3])
        s = socket.socket(socket.AF_PACKET, socket.SOCK_RAW)
        s.bind((ifc, 0))
        f = make("marker", ifc, own_mac(ifc))
        sent = 0
        t0 = time.time()
        for _ in range(n):
            try:
                s.send(f)
                sent += 1
            except OSError:
                time.sleep(0.0005)
        return out({"sent": sent, "secs": round(time.time() - t0, 2)})
    if c == "tcp-listen":
        s = socket.socket()
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        s.bind(("0.0.0.0", int(a[2])))
        s.listen(8)
        s.settimeout(0.5)
        end = time.time() + float(a[3])
        n, peers = 0, []
        while time.time() < end:
            try:
                k, p = s.accept()
                n += 1
                peers.append(p[0])
                k.sendall(b"hello-from-victim\n")
                k.close()
            except socket.timeout:
                pass
        return out({"accepted": n, "peers": peers})
    if c == "tcp-connect":
        s = socket.socket()
        s.settimeout(float(a[4]))
        try:
            s.connect((a[2], int(a[3])))
            d = s.recv(64)
            return out({"connected": True, "data": d.decode(errors="replace")})
        except OSError as e:
            return out({"connected": False, "err": str(e)})
    if c == "udp-send":
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.sendto(b"x", (a[2], int(a[3])))
        return out({"sent": True})
    if c == "icmp-ping":
        s = socket.socket(socket.AF_INET, socket.SOCK_RAW, socket.IPPROTO_ICMP)
        s.settimeout(float(a[3]))
        hdr = struct.pack("!BBHHH", 8, 0, 0, 0x4242, 1) + b"hxocc"
        hdr = hdr[:2] + struct.pack("!H", checksum(hdr)) + hdr[4:]
        s.sendto(hdr, (a[2], 0))
        try:
            while True:
                d, p = s.recvfrom(1500)
                if p[0] == a[2] and d[20] == 0:
                    return out({"reply": True})
        except socket.timeout:
            return out({"reply": False})
    if c == "vsock-connect":
        s = socket.socket(socket.AF_VSOCK, socket.SOCK_STREAM)
        s.settimeout(8)
        try:
            s.connect((int(a[2]), int(a[3])))
            s.sendall(b'{"op":"copy","to":"x","size":1}\nA')
            s.settimeout(3)
            try:
                r = s.recv(200)
            except OSError as e:
                r = b"recv:" + str(e).encode()
            return out({"connected": True, "reply": r.decode(errors="replace")})
        except OSError as e:
            return out({"connected": False, "err": f"{e.errno} {e.strerror}"})
    if c == "vsock-device":
        # a virtio device with id 0x0013 is the vsock device; without one the kernel only has its loopback (local CID 1)
        import glob
        has = any(open(p).read().strip() == "0x0013" for p in glob.glob("/sys/bus/virtio/devices/*/device"))
        cid = None
        try:
            import fcntl
            fd = os.open("/dev/vsock", os.O_RDONLY)
            cid = struct.unpack("I", fcntl.ioctl(fd, 0x7B9, b"\0\0\0\0"))[0]
        except Exception:  # noqa: BLE001
            pass
        return out({"virtio_vsock": has, "local_cid": cid})
    raise SystemExit("unknown command " + c)


if __name__ == "__main__":
    main(sys.argv)
