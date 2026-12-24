import json, re

# --------------------------------------------------------------------------------------------------- mocks
CT = [
    {"id": "ct-web", "vmid": "ct-web", "name": "web-proxy", "hostname": "web-proxy", "node": "", "runtime": "podman", "image": "docker.io/library/nginx:alpine", "status": "running", "cpus": 2, "maxmem": 536870912, "memory": 512, "created_at": "2026-12-20T10:00:00Z"},
    {"id": "ct-db", "vmid": "ct-db", "name": "pg-main", "hostname": "pg-main", "node": "", "runtime": "docker", "image": "postgres:16", "status": "running", "cpus": 4, "maxmem": 2147483648, "memory": 2048, "created_at": "2026-12-19T09:00:00Z"},
    {"id": "ct-old", "vmid": "ct-old", "name": "scratch", "hostname": "scratch", "node": "", "runtime": "lxc", "image": "alpine/3.22", "status": "stopped", "cpus": 1, "maxmem": 268435456, "memory": 256, "created_at": "2026-12-01T09:00:00Z"},
]
RUNTIMES = {"runtimes": [{"runtime": "podman", "label": "Podman", "compiled": True, "available": True, "version": "5.3.1", "reason": None, "message": None, "hint": None},
                         {"runtime": "docker", "label": "Docker", "compiled": True, "available": True, "version": "27.4.0", "reason": None, "message": None, "hint": None},
                         {"runtime": "lxc", "label": "LXC", "compiled": True, "available": True, "version": "6.0.0", "reason": None, "message": None, "hint": None}],
            "default": "podman", "host": {"cpus": 8, "memory_mb": 32768, "memory_reserve_mb": 2048, "max_vm_memory_mb": 28000, "default_disk_available_gb": 200}, "lxc_disk_available_gb": 200}
MOCKS = {
    "/api/containers": CT,
    "/api/containers/runtimes": RUNTIMES,
    "/api/images": [{"id": "sha256:aaaa1111bbbb2222", "repo_tags": ["docker.io/library/nginx:alpine"], "size": 52428800, "created": 1792000000},
                    {"id": "sha256:cccc3333dddd4444", "repo_tags": ["postgres:16"], "size": 436207616, "created": 1791000000}],
    "/api/volumes": [{"name": "pgdata", "driver": "local", "mountpoint": "/var/lib/containers/storage/volumes/pgdata/_data"}],
    "/api/container-networks": [{"id": "net1abc", "name": "podman", "driver": "bridge", "scope": "local"}],
    "/api/stacks": [{"id": "st1", "name": "blog", "runtime": "podman", "services": [{"service_name": "web", "container_id": "ct-web"}, {"service_name": "db", "container_id": "ct-db"}], "created_at": 1792000000, "updated_at": 1792000100, "unsupported_features": [], "compose_yaml": "services:\n  web:\n    image: nginx:alpine\n"}],
}


def install_mocks(ctx):
    def handler(route):
        p = re.sub(r"\?.*$", "", route.request.url.split("/api", 1)[1])
        p = "/api" + p
        if route.request.method == "GET" and p in MOCKS:
            return route.fulfill(status=200, content_type="application/json", body=json.dumps(MOCKS[p]))
        m = re.match(r"^/api/containers/([^/]+)$", p)
        if route.request.method == "GET" and m:
            c = next((c for c in CT if c["id"] == m.group(1)), None)
            if c:
                return route.fulfill(status=200, content_type="application/json", body=json.dumps(c))
        if re.match(r"^/api/containers/[^/]+/(logs|exec|console|events)-ticket$", p) or p == "/api/containers/events-ticket":
            return route.fulfill(status=200, content_type="application/json", body=json.dumps({"ticket": "mock", "ws_path": "/mockws"}))
        return route.fallback()
    ctx.route("**/api/**", handler)

    def ws(w):
        w.accept = None
        srv = w
        def on_msg(m):
            try:
                w.send("\r\n$ " + (m if isinstance(m, str) else m.decode()).replace("\r", "") + "\r\n")
            except Exception:
                pass
        w.on_message(on_msg)
        try:
            w.send("2026-12-23 10:00:01 [notice] nginx: start worker processes\r\n2026-12-23 10:00:02 [info] listening on 0.0.0.0:80\r\n/ # ")
        except Exception:
            pass
    ctx.route_web_socket(re.compile(r".*/mockws.*|.*ws.*ticket.*|.*/api/.*/(logs|exec|console|events).*"), ws)


