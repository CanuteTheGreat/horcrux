"""Use real ALSA streams on virtual PulseAudio devices for the desktop audio e2e."""
import array
import base64
from contextlib import contextmanager
import math
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time
import wave

from hx_console_files_native import _fingerprint


@contextmanager
def process(argv, **kwargs):
    proc = subprocess.Popen(argv, **kwargs)
    try:
        yield proc
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


@contextmanager
def virtual_audio(out):
    """Private 44.1 kHz playback sink and a 48 kHz source fed with a tone."""
    with tempfile.TemporaryDirectory(prefix="hxc-pulse-") as tmp:
        tmp = Path(tmp)
        tmp.chmod(0o755)
        sock = f"unix:{tmp}/native"
        pcm = tmp / "asound.conf"
        pcm.write_text("pcm.!default { type pulse }\n")
        env = dict(os.environ, PULSE_SERVER=sock, ALSA_CONFIG_PATH=str(pcm),
                   PULSE_SINK="hxplay", PULSE_SOURCE="hxmic.monitor",
                   XDG_CONFIG_HOME=str(tmp))
        cmd = ["pulseaudio", "-n", "--daemonize=no", "--exit-idle-time=-1", "--use-pid-file=no"]
        if os.getuid() == 0:
            # pulseaudio refuses root: run it as nobody (the private socket
            # accepts anonymous clients)
            tmp.chmod(0o777)
            env["HOME"] = str(tmp)
            cmd = ["setpriv", "--reuid=65534", "--regid=65534", "--clear-groups"] + cmd
        cmd += [
            f"--load=module-native-protocol-unix socket={tmp}/native auth-anonymous=1",
            "--load=module-null-sink sink_name=hxplay rate=44100",
            "--load=module-null-sink sink_name=hxmic rate=48000",
        ]
        with open(out / "pulseaudio.log", "wb") as log, process(cmd, env=env, stderr=log):
            for _ in range(50):
                if (tmp / "native").exists():
                    break
                time.sleep(0.1)
            subprocess.run(["pactl", "info"], env=env, check=True, stdout=subprocess.DEVNULL)
            yield env, tmp


def frequency(path, rate):
    """Tone frequency: median interval between rising crossings, which
    dropouts (gaps) do not bias."""
    samples = array.array("h")
    samples.frombytes(Path(path).read_bytes())
    if sys.byteorder != "little":
        samples.byteswap()
    intervals = []
    last = None
    positive = False
    for i, s in enumerate(samples):
        if s < -400:
            positive = False
        elif s > 400 and not positive:
            positive = True
            if last is not None and i - last < rate // 100:
                intervals.append(i - last)
            last = i
    if len(intervals) < 200:
        return 0
    return rate / statistics.median(intervals)


def guest_recording(log, output, offset):
    end = time.monotonic() + 120
    while time.monotonic() < end:
        with open(log, "rb") as stream:
            stream.seek(offset)
            raw = stream.read().replace(b"\r", b"")
        if b"HXMIC_END" in raw:
            output.with_suffix(".serial").write_bytes(raw)
            payload = raw.rsplit(b"HXMIC_BEGIN", 1)[-1].split(b"HXMIC_END", 1)[0]
            data = bytearray()
            for line in payload.split(b"\n"):
                line = b"".join(line.split())
                if len(line) == 64:  # damaged lines are dropped
                    try:
                        data += bytes.fromhex(line.decode())
                    except ValueError:
                        pass
            output.write_bytes(bytes(data))
            return
        time.sleep(0.2)
    raise AssertionError(f"guest microphone recording did not finish: {raw[-500:]!r}")


@contextmanager
def desktop_audio(check, results, out, base_url, vm_id, binary, sessions, type_text, serial_log):
    out = Path(out)
    playback = out / "desktop-playback.pcm"
    recording = out / "guest-recording.pcm"
    with virtual_audio(out) as (env, tmp):
        # 997 Hz in the capture device, distinct from the guest's 440 Hz.
        tone = tmp / "tone.wav"
        with wave.open(str(tone), "wb") as f:
            f.setparams((1, 2, 48000, 0, "NONE", "not compressed"))
            one_sec = array.array("h", (int(12000 * math.sin(2 * math.pi * 997 * i / 48000))
                                       for i in range(48000)))
            if sys.byteorder != "little":
                one_sec.byteswap()
            # Long enough to outlast the harness steps between the mic start
            # and the guest's recording (a loaded runner took >45 s, so the
            # tone had ended and the guest recorded silence/its own 440 Hz).
            f.writeframes(one_sec.tobytes() * 900)
        argv = [binary, "--headless", "--node", base_url, "--user", "admin", "--vm", vm_id,
                "--cert-sha256", _fingerprint(base_url), "--warmup-secs", "30",
                "--play-audio", "--microphone", "--volume", "60",
                # Without a hold the headless client says bye right after the
                # warm-up (~30 s) and the guest then records with no mic source
                # (the node ended the desktop session 31 s after it started in
                # run 17818; guest recorded 842 Hz, earlier runs 444 Hz). The
                # context manager terminates it when the step is done.
                "--hold-secs", "900"]
        record_argv = ["parecord", "--raw", "--format=s16le", "--channels=1", "--rate=44100",
                       "--device=hxplay.monitor"]
        with open(out / "desktop-audio.log", "wb") as log, open(playback, "wb") as pcm, \
                process(["paplay", "--device=hxmic", str(tone)], env=env), \
                process(record_argv, env=env, stdout=pcm), \
                process(argv, env=dict(env, HORCRUX_PASSWORD="admin"), stdout=log, stderr=log) as app:
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline and app.poll() is None:
                if any(s["stats"]["microphone_packets"] > 10 for s in sessions()):
                    break
                time.sleep(0.2)
            else:
                raise AssertionError("desktop microphone did not start; see desktop-audio.log")
            # The surrounding harness now plays the guest's outgoing tone.
            yield
            # The guest's typed lines run one after another on its console, so
            # on a loaded runner its own 440 Hz speaker-test can still be
            # draining when the recording starts and the guest then records
            # that residue (444 Hz, runs 15264 and 15378) instead of the
            # desktop's 997 Hz. The recording is repeated a few times; the
            # 997 Hz assertion below is unchanged.
            mic_hz = 0
            for attempt in range(4):
                if attempt:
                    time.sleep(10)
                offset = Path(serial_log).stat().st_size if Path(serial_log).exists() else 0
                type_text("sh /media/*/hxapk/play.sh record\n")
                guest_recording(serial_log, recording, offset)
                mic_hz = frequency(recording, 16000)
                pcm = array.array("h")
                pcm.frombytes(recording.read_bytes()[: len(recording.read_bytes()) // 2 * 2])
                peak = max(map(abs, pcm), default=0)
                print(f"desktop microphone attempt {attempt + 1}: guest recorded {mic_hz} Hz "
                      f"({len(pcm)} samples, peak {peak}, node mic packets "
                      f"{[x['stats']['microphone_packets'] for x in sessions()]})", flush=True)
                if abs(mic_hz - 997) <= 15:
                    break

    play_hz = frequency(playback, 44100)
    check(abs(play_hz - 440) <= 15, f"desktop decodes and plays the guest tone on its audio device ({play_hz} Hz)")
    check(abs(mic_hz - 997) <= 15, f"guest records the desktop microphone tone through its sound card ({mic_hz} Hz)")
    results["desktop_audio"] = {"playback_hz": play_hz, "guest_recording_hz": mic_hz}
