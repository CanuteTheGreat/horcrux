#!/usr/bin/env python3
"""Standby image store client: publish linux/amd64 app images to the home image store on azkaban and fetch them.

Store backends (Backblaze B2 is gone for good, 2026-12-16; the S3 one below is kept only for other S3 stores):
  STANDBY_STORE=dir:/bulk/standby-images      a directory (the standby host reads it; the `serve` side writes it)
  STANDBY_STORE=ssh:standby-images@azkaban[:port]   CI side: every operation is one ssh call; on azkaban the account's authorized_keys
                     forced command is `standby-image.py serve` (restrict, no pty/forwarding), which validates the key names and
                     touches only STANDBY_STORE_DIR (default /bulk/standby-images). STANDBY_SSH_KEY = path of the private key file,
                     or STANDBY_SSH_KEY_DATA = its content (a CI secret); STANDBY_SSH_KNOWN_HOSTS optional pinned known_hosts file.
                     CI runners: also set CF_ACCESS_CLIENT_ID / CF_ACCESS_CLIENT_SECRET (Cloudflare Access service token) and use
                     STANDBY_STORE=ssh:standby-images@binhost-ssh.canutethegreat.com : ssh then goes through `cloudflared access ssh`
                     (pinned release binary downloaded when absent) to the loopback sshd on azkaban; the host key is pinned.
  (unset)  S3, see below.

One file, copied verbatim into every app repo that publishes a standby image (keep the copies identical; the canonical
copy lives with the standby tooling). Stdlib only: SigV4 is signed here (old curl --aws-sigv4 builds fail on B2).
Used by CI (publish) and by the standby host (fetch). Layout: <prefix>/<name>/<tag>.tar.zst + .sig,
<prefix>/<name>/latest (text: newest tag).
Credentials from the environment, never from argv:
  STANDBY_S3_URL     https://<s3 endpoint>/<bucket>   (region = 2nd label of the host, e.g. s3.us-west-002.x -> us-west-002)
  STANDBY_S3_KEY_ID / STANDBY_S3_KEY
  STANDBY_S3_REGION  optional override
  STANDBY_SIGNING_KEY  (publish) OpenSSH private key; signature = ssh-keygen -Y sign -n $STANDBY_SIG_NAMESPACE
  STANDBY_SIG_NAMESPACE  default ctg-standby (separate from the deploy-drop namespace, so a standby tarball can never
                     be replayed as a deploy drop)
  STANDBY_KEEP       (publish) tags kept per image, default 3
  STANDBY_FORCE=1    (publish) re-upload even when <tag>.tar.zst + .sig already exist (default: skip, e.g. a scheduled
                     rebuild of an unchanged commit)
Usage:
  standby-image.py publish <local image ref>[,<ref>...] <prefix>/<name> <tag>
        several comma-separated refs go into ONE tarball (one `docker save`: shared layers are stored once, every
        ref keeps its tag, e.g. the oops lab images); refuses a non-amd64 image; docker save | zstd, sign, upload .sig then .tar.zst, set latest, prune old tags
  standby-image.py exists <prefix>/<name> <tag>   exit 0 when <tag>.tar.zst and its .sig are both stored
  standby-image.py put <local file> <key>        (retries with backoff; the object store drops PUTs in bursts)
  standby-image.py put-text <key> <text>
  standby-image.py get <key> <local file>        (writes <file>.part, renames when complete)
  standby-image.py cat <key>
  standby-image.py ls <prefix>                    (prints: key<TAB>size<TAB>last-modified)
  standby-image.py rm <key>...
  standby-image.py prune <prefix> <keep> [protect-tag...]
        keep the newest <keep> '<tag>.tar.zst' objects (by upload time) under <prefix>, delete older ones and their .sig
"""
import datetime, hashlib, hmac, http.client, os, re, shutil, subprocess, sys, tempfile, time, urllib.parse
import xml.etree.ElementTree as ET

RETRIES = int(os.environ.get('STANDBY_S3_RETRIES', '6'))


def cfg():
    url = os.environ['STANDBY_S3_URL'].rstrip('/')
    u = urllib.parse.urlsplit(url)
    bucket = u.path.strip('/')
    region = os.environ.get('STANDBY_S3_REGION') or u.hostname.split('.')[1]
    return u.scheme, u.hostname, u.port, bucket, region, os.environ['STANDBY_S3_KEY_ID'], os.environ['STANDBY_S3_KEY']


def _sign(key, msg):
    return hmac.new(key, msg.encode(), hashlib.sha256).digest()


def request(method, key='', query=None, body=None, length=None, stream_to=None):
    scheme, host, port, bucket, region, kid, secret = cfg()
    path = '/' + bucket + ('/' + urllib.parse.quote(key, safe='/~') if key else '')
    q = sorted((query or {}).items())
    qs = '&'.join(f"{urllib.parse.quote(k, safe='~')}={urllib.parse.quote(str(v), safe='~')}" for k, v in q)
    now = datetime.datetime.now(datetime.timezone.utc)
    amzdate, day = now.strftime('%Y%m%dT%H%M%SZ'), now.strftime('%Y%m%d')
    payload = 'UNSIGNED-PAYLOAD'
    hdrs = {'host': host + (f':{port}' if port else ''), 'x-amz-content-sha256': payload, 'x-amz-date': amzdate}
    signed = ';'.join(sorted(hdrs))
    canon = '\n'.join([method, path, qs, ''.join(f'{k}:{hdrs[k]}\n' for k in sorted(hdrs)), signed, payload])
    scope = f'{day}/{region}/s3/aws4_request'
    sts = '\n'.join(['AWS4-HMAC-SHA256', amzdate, scope, hashlib.sha256(canon.encode()).hexdigest()])
    k = _sign(_sign(_sign(_sign(('AWS4' + secret).encode(), day), region), 's3'), 'aws4_request')
    sig = hmac.new(k, sts.encode(), hashlib.sha256).hexdigest()
    h = dict(hdrs)
    h['Authorization'] = f'AWS4-HMAC-SHA256 Credential={kid}/{scope}, SignedHeaders={signed}, Signature={sig}'
    h['User-Agent'] = 'ctg-standby-s3/1.0'
    if length is not None:
        h['Content-Length'] = str(length)
    conn = (http.client.HTTPSConnection if scheme == 'https' else http.client.HTTPConnection)(host, port, timeout=int(os.environ.get("STANDBY_S3_TIMEOUT", "90")))
    conn.request(method, path + ('?' + qs if qs else ''), body=body, headers=h)
    r = conn.getresponse()
    if stream_to is not None and r.status == 200:
        stream_to.seek(0); stream_to.truncate()
        want, got = r.getheader('Content-Length'), 0
        while True:
            chunk = r.read(1 << 20)
            if not chunk:
                break
            stream_to.write(chunk); got += len(chunk)
        if want is not None and int(want) != got:
            conn.close()
            raise http.client.IncompleteRead(b'', int(want) - got)   # retried by retry()
        data = b''
    else:
        data = r.read()
    conn.close()
    return r.status, data


def retry_call(what, fn):
    err = ''
    for i in range(RETRIES):
        try:
            fn()
            return
        except OSError as e:
            err = repr(e)
        print(f'standby-store: {what} attempt {i + 1}/{RETRIES} failed: {err}', file=sys.stderr)
        time.sleep(min(60, 5 * 2 ** i))
    sys.exit(f'standby-store: {what} failed: {err}')


def retry(what, fn):
    err = ''
    for i in range(RETRIES):
        try:
            st, data = fn()
            if st < 300:
                return st, data
            err = f'HTTP {st} {data[:200]!r}'
            if st in (400, 401, 403, 404):
                break
        except (OSError, http.client.HTTPException) as e:
            err = repr(e)
        print(f'standby-s3: {what} attempt {i + 1}/{RETRIES} failed: {err}', file=sys.stderr)
        time.sleep(min(60, 5 * 2 ** i))
    sys.exit(f'standby-s3: {what} failed: {err}')


# ---------------------------------------------------------------- dir / ssh store
STORE = os.environ.get('STANDBY_STORE', '')
KEY_RE = re.compile(r'^[A-Za-z0-9][A-Za-z0-9._@+/-]*$')


def _safe(key):
    if not KEY_RE.match(key) or '..' in key.split('/') or '//' in key:
        sys.exit(f'standby-image: bad key {key!r}')
    return key


def _root():
    return STORE[4:] if STORE.startswith('dir:') else os.environ.get('STANDBY_STORE_DIR', '/bulk/standby-images')


def _fp(key):
    return os.path.join(_root(), _safe(key))


def d_put(src, key):
    dst = _fp(key)
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    tmp = dst + '.part'
    with open(src, 'rb') as i, open(tmp, 'wb') as o:
        shutil.copyfileobj(i, o, 1 << 20)
        o.flush(); os.fsync(o.fileno())
    os.replace(tmp, dst)


def d_ls(prefix):
    out, root = [], _root()
    for dp, _, fns in os.walk(root):
        for fn in fns:
            if fn.endswith('.part'):
                continue
            k = os.path.relpath(os.path.join(dp, fn), root)
            if k.startswith(prefix):
                st = os.stat(os.path.join(dp, fn))
                out.append((k, st.st_size, datetime.datetime.fromtimestamp(st.st_mtime, datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%S.000Z')))
    return sorted(out)


def d_rm(keys):
    for k in keys:
        try:
            os.unlink(_fp(k))
        except FileNotFoundError:
            pass


# host key of the home origin sshd behind the tunnel (azkaban-binhost sshd, same as gentoo-binhost config/binhost-ssh-known-hosts)
PINNED_HOSTS = ['binhost-ssh.canutethegreat.com']
PINNED_HOSTKEY = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMCOc53jwpEJmVcBu6HA6FuFRl+1RYsmnPi7Z7kJc0UR'
CLOUDFLARED_VERSION = '2026.12.1'
CLOUDFLARED_SHA256 = {'amd64': '0b11d07d65a43a66da5f9a883a8defe8aa5da0d69b4cfcf461601cd32cbf7657',
                      'arm64': 'b577984c074b37547753266775915340caf31b43893d26f62093bec172b89ae9'}


def _cloudflared():
    """cloudflared on PATH, else the pinned release binary (sha256 checked) downloaded once into a temp dir."""
    p = shutil.which('cloudflared')
    if p:
        return p
    if getattr(_cloudflared, 'path', None):
        return _cloudflared.path
    import platform
    arch = {'x86_64': 'amd64', 'aarch64': 'arm64'}.get(platform.machine())
    if arch is None:
        sys.exit(f'standby-image: no cloudflared for {platform.machine()}')
    d = tempfile.mkdtemp(prefix='standby-cf-')
    dst = os.path.join(d, 'cloudflared')
    url = f'https://github.com/cloudflare/cloudflared/releases/download/{CLOUDFLARED_VERSION}/cloudflared-linux-{arch}'
    err = ''
    for i in range(4):
        r = subprocess.run(['curl', '-fsSL', '--retry', '3', '-o', dst, url], capture_output=True)
        if r.returncode == 0 and hashlib.sha256(open(dst, 'rb').read()).hexdigest() == CLOUDFLARED_SHA256[arch]:
            os.chmod(dst, 0o755)
            import atexit; atexit.register(lambda: shutil.rmtree(d, ignore_errors=True))
            _cloudflared.path = dst
            return dst
        err = r.stderr.decode()[:200] or 'sha256 mismatch'
        time.sleep(5 * (i + 1))
    sys.exit(f'standby-image: cannot fetch cloudflared: {err}')


def ssh_run(args, stdin=None, stdout=None, check=True):
    host = STORE[4:]
    port = []
    if re.search(r':\d+$', host):
        host, p = host.rsplit(':', 1); port = ['-p', p]
    cmd = ['ssh', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=20'] + port
    keyf = os.environ.get('STANDBY_SSH_KEY')
    if os.environ.get('STANDBY_SSH_KEY_DATA'):   # CI secret as a value: written once to a 0600 temp file, removed at exit
        if not getattr(ssh_run, 'tmpkey', None):
            fd, ssh_run.tmpkey = tempfile.mkstemp(prefix='standby-ssh-')
            os.write(fd, (os.environ['STANDBY_SSH_KEY_DATA'].strip() + '\n').encode()); os.close(fd)
            import atexit; atexit.register(lambda: os.path.exists(ssh_run.tmpkey) and os.unlink(ssh_run.tmpkey))
        keyf = ssh_run.tmpkey
    if keyf:
        cmd += ['-i', keyf, '-o', 'IdentitiesOnly=yes']
    env = None
    if os.environ.get('CF_ACCESS_CLIENT_ID') and os.environ.get('CF_ACCESS_CLIENT_SECRET'):
        # CI runners cannot reach azkaban's sshd (home LAN only): the origin is the Cloudflare tunnel hostname behind an Access service
        # token (the binhost's `binhost-ssh` hostname, its loopback sshd also serves this account). The token travels in the environment.
        cmd += ['-o', 'ProxyCommand=' + _cloudflared() + ' access ssh --hostname %h']
        env = dict(os.environ, TUNNEL_SERVICE_TOKEN_ID=os.environ['CF_ACCESS_CLIENT_ID'],
                   TUNNEL_SERVICE_TOKEN_SECRET=os.environ['CF_ACCESS_CLIENT_SECRET'])
        if not os.environ.get('STANDBY_SSH_KNOWN_HOSTS'):
            if not getattr(ssh_run, 'tmpkh', None):
                fd, ssh_run.tmpkh = tempfile.mkstemp(prefix='standby-kh-')
                os.write(fd, (''.join(f'{h} {PINNED_HOSTKEY}\n' for h in PINNED_HOSTS)).encode()); os.close(fd)
                import atexit; atexit.register(lambda: os.path.exists(ssh_run.tmpkh) and os.unlink(ssh_run.tmpkh))
            cmd += ['-o', 'UserKnownHostsFile=' + ssh_run.tmpkh, '-o', 'StrictHostKeyChecking=yes']
    if os.environ.get('STANDBY_SSH_KNOWN_HOSTS'):
        cmd += ['-o', 'UserKnownHostsFile=' + os.environ['STANDBY_SSH_KNOWN_HOSTS'], '-o', 'StrictHostKeyChecking=yes']
    r = subprocess.run(cmd + [host, ' '.join(args)], stdin=stdin, stdout=stdout, text=False, env=env)
    if check and r.returncode:
        raise OSError(f'ssh store {args[0]} rc={r.returncode}')
    return r


def serve():
    """Forced-command side on azkaban: SSH_ORIGINAL_COMMAND = put KEY | get KEY | cat KEY | ls PREFIX | rm KEY... ; data on stdin/stdout."""
    a = os.environ.get('SSH_ORIGINAL_COMMAND', '').split()
    if not a:
        sys.exit('standby-image serve: no command')
    c, rest = a[0], a[1:]
    if c == 'put' and len(rest) in (1, 2):
        # `put KEY SIZE`: read exactly SIZE bytes (cloudflared's ProxyCommand does not pass the client's EOF on, so EOF cannot end the
        # upload); `put KEY` reads to EOF (direct ssh).
        key = _safe(rest[0]); dst = _fp(key)
        left = int(rest[1]) if len(rest) == 2 else None
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        tmp = dst + '.part'
        with open(tmp, 'wb') as o:
            while left is None or left > 0:
                b = sys.stdin.buffer.read(min(1 << 20, left) if left is not None else 1 << 20)
                if not b:
                    break
                o.write(b)
                if left is not None:
                    left -= len(b)
            if left:
                os.unlink(tmp); sys.exit('standby-image serve: short upload')
            o.flush(); os.fsync(o.fileno())
        os.replace(tmp, dst)
    elif c in ('get', 'cat') and len(rest) == 1:
        with open(_fp(rest[0]), 'rb') as f:
            shutil.copyfileobj(f, sys.stdout.buffer, 1 << 20)
    elif c == 'ls' and len(rest) <= 1:
        for k, s, m in d_ls(rest[0] if rest else ''):
            print(f'{k}\t{s}\t{m}')
    elif c == 'rm' and rest:
        d_rm(rest)
    else:
        sys.exit('standby-image serve: refused')


def s_put(src, key):
    _safe(key)
    with open(src, 'rb') as f:
        ssh_run(['put', key, str(os.fstat(f.fileno()).st_size)], stdin=f)


def s_get(key, path):
    with open(path + '.part', 'wb') as f:
        ssh_run(['get', _safe(key)], stdout=f)
    os.replace(path + '.part', path)


def s_ls(prefix):
    with tempfile.TemporaryFile() as f:
        ssh_run(['ls', prefix] if prefix else ['ls'], stdout=f)
        f.seek(0)
        out = []
        for line in f.read().decode().splitlines():
            k, s, m = line.split('\t')
            out.append((k, int(s), m))
        return out


def put(path, key):
    size = os.path.getsize(path)
    if STORE:
        retry_call(f'put {key}', lambda: (d_put if STORE.startswith('dir:') else s_put)(path, key))
        print(f'uploaded {key} ({size} bytes)')
        return

    def go():
        with open(path, 'rb') as f:
            return request('PUT', key, body=f, length=size)
    retry(f'put {key}', go)
    print(f'uploaded {key} ({size} bytes)')


def put_text(key, text):
    b = text.encode()
    if STORE:
        with tempfile.NamedTemporaryFile() as f:
            f.write(b); f.flush()
            retry_call(f'put {key}', lambda: (d_put if STORE.startswith('dir:') else s_put)(f.name, key))
        return
    retry(f'put {key}', lambda: request('PUT', key, body=b, length=len(b)))


def get(key, path):
    if STORE:
        if STORE.startswith('dir:'):
            tmp = path + '.part'
            shutil.copyfile(_fp(key), tmp); os.replace(tmp, path)
        else:
            retry_call(f'get {key}', lambda: s_get(key, path))
        return

    def go():
        with open(path + '.part', 'wb') as f:
            st, data = request('GET', key, stream_to=f)
        return st, data
    retry(f'get {key}', go)
    os.replace(path + '.part', path)


def cat(key):
    if STORE:
        with tempfile.NamedTemporaryFile() as f:
            if STORE.startswith('dir:'):
                shutil.copyfile(_fp(key), f.name)
            else:
                ssh_run(['cat', _safe(key)], stdout=f)
            f.seek(0); sys.stdout.write(f.read().decode())
        return
    st, data = retry(f'get {key}', lambda: request('GET', key))
    sys.stdout.write(data.decode())


def ls(prefix):
    if STORE:
        return d_ls(prefix) if STORE.startswith('dir:') else s_ls(prefix)
    out, token = [], None
    ns = '{http://s3.amazonaws.com/doc/2006-03-01/}'
    while True:
        q = {'list-type': '2', 'prefix': prefix}
        if token:
            q['continuation-token'] = token
        st, data = retry(f'list {prefix}', lambda: request('GET', '', query=q))
        root = ET.fromstring(data)
        for c in root.findall(ns + 'Contents'):
            out.append((c.find(ns + 'Key').text, int(c.find(ns + 'Size').text), c.find(ns + 'LastModified').text))
        if root.findtext(ns + 'IsTruncated') == 'true':
            token = root.findtext(ns + 'NextContinuationToken')
        else:
            return out


def rm(keys):
    if STORE:
        if STORE.startswith('dir:'):
            d_rm(keys)
        else:
            ssh_run(['rm'] + [_safe(k) for k in keys])
        return
    for k in keys:
        retry(f'delete {k}', lambda: request('DELETE', k))


def prune(prefix, keep, protect):
    objs = ls(prefix)
    tars = sorted([o for o in objs if o[0].endswith('.tar.zst')], key=lambda o: o[2], reverse=True)
    for key, _, _ in tars[keep:]:
        tag = key.rsplit('/', 1)[1][:-len('.tar.zst')]
        if tag in protect:
            continue
        rm([key] + ([key + '.sig'] if any(o[0] == key + '.sig' for o in objs) else []))
        print(f'pruned {key}')


def exists(dest, tag):
    keys = {k for k, _, _ in ls(f'{dest}/{tag}.tar.zst')}
    return f'{dest}/{tag}.tar.zst' in keys and f'{dest}/{tag}.tar.zst.sig' in keys


def publish(ref, dest, tag):
    if os.environ.get('STANDBY_FORCE') != '1' and exists(dest, tag):
        print(f'{dest}/{tag}.tar.zst already stored; nothing to do')
        return
    want = os.environ.get('STANDBY_ARCH', 'amd64')
    refs = [r for r in ref.split(',') if r]
    for r in refs:
        arch = subprocess.run(['docker', 'image', 'inspect', r, '--format', '{{.Architecture}}'], capture_output=True,
                              text=True, check=True).stdout.strip()
        if arch != want:
            sys.exit(f'standby-image: {r} is {arch}, refusing (standby images are {want})')
    keep = int(os.environ.get('STANDBY_KEEP', '3'))
    ns = os.environ.get('STANDBY_SIG_NAMESPACE', 'ctg-standby')
    d = tempfile.mkdtemp(prefix='standby-image-')
    tar, keyf = os.path.join(d, 'image.tar.zst'), os.path.join(d, 'k')
    try:
        save = subprocess.Popen(['docker', 'save'] + refs, stdout=subprocess.PIPE)
        with open(tar, 'wb') as f:
            z = subprocess.run(['zstd', '-q', '-T0', '-10', '-c'], stdin=save.stdout, stdout=f)
        save.stdout.close()
        if save.wait() or z.returncode:
            sys.exit('standby-image: docker save | zstd failed')
        fd = os.open(keyf, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        os.write(fd, (os.environ['STANDBY_SIGNING_KEY'].strip() + '\n').encode()); os.close(fd)
        subprocess.run(['ssh-keygen', '-q', '-Y', 'sign', '-f', keyf, '-n', ns, tar], check=True)
        os.unlink(keyf)
        base = f'{dest}/{tag}.tar.zst'
        put(tar + '.sig', base + '.sig')   # signature first: a reader never sees a tarball without one
        put(tar, base)
        put_text(f'{dest}/latest', tag + '\n')
        prune(dest + '/', keep, {tag})
        print(f'published {len(refs)} image(s) {ref[:200]} -> {base}')
    finally:
        for p in (keyf, tar, tar + '.sig'):
            if os.path.exists(p):
                os.unlink(p)
        os.rmdir(d)


def main(a):
    if not a:
        sys.exit(__doc__)
    c = a[0]
    if c == 'serve':
        serve()
    elif c == 'publish':
        publish(a[1], a[2].strip('/'), a[3])
    elif c == 'exists':
        sys.exit(0 if exists(a[1].strip('/'), a[2]) else 1)
    elif c == 'put':
        put(a[1], a[2])
    elif c == 'put-text':
        put_text(a[1], a[2])
    elif c == 'get':
        get(a[1], a[2])
    elif c == 'cat':
        cat(a[1])
    elif c == 'ls':
        for k, s, t in ls(a[1]):
            print(f'{k}\t{s}\t{t}')
    elif c == 'rm':
        rm(a[1:])
    elif c == 'prune':
        prune(a[1], int(a[2]), set(a[3:]))
    else:
        sys.exit(__doc__)


if __name__ == '__main__':
    main(sys.argv[1:])
