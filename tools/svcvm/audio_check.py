"""Judging a recording of the emulated codec output (hda.wav of the nested L1 test): which tones are in it.

Why not "peak of the quiet tone below 5 % of the loud one" (run 69554 on da5bfa17: 977 Hz peak 693, 2711 Hz peak 650 of 12000; nothing was sent at 2711 Hz at all,
the byte counters said fwd=0): a single 100 ms block in which the loud tone has a dropout (the emulated codec under load repeats or zeroes samples) leaks
into EVERY frequency, so the maximum over 700 s of recording is the worst dropout, not a sound. A real leak is different: it is narrow-band and present in
block after block. So a tone counts as present in a block only when it stands out of the noise floor OF THE SAME BLOCK (median of reference frequencies that
around it), and as leaked when that happens in several blocks. The byte counters (fwd=0, muted=N) stay the hard proof, checked separately by the caller.
"""
import array, math, sys

BLOCK = 4800            # 0.1 s at 48 kHz
RATE = 48000
# the floor of a tone is the median level at these offsets (Hz) around it: outside the Hann main lobe (+-40 Hz), close enough that the leakage of a dropout
# (smooth over some hundred Hz, falling with the distance from the loud tone) is the same there as at the tone itself
NEIGH = [-220, -130, -60, 60, 130, 220]
STAND_OUT = 4.0         # a tone must be this many times (12 dB) above the floor of its block
MIN_FRAC = 0.01         # and at least this much of the loud reference tone: 1 % = -40 dB; a leak of 2 to 5 % is above it
MIN_BLOCKS = 3          # leak: seen in at least this many blocks (a dropout hits one or two)


def goertzel(seg, f, window):
    n = len(seg)
    w = 2 * math.pi * f / RATE; c = 2 * math.cos(w); s1 = s2 = 0.0
    for x, k in zip(seg, window):
        s0 = x * k + c * s1 - s2; s2, s1 = s1, s0
    return 2 * math.sqrt(max(s1 * s1 + s2 * s2 - c * s1 * s2, 0.0)) / (n * 0.5)   # Hann window: coherent gain 0.5


def read_mono(path):
    raw = open(path, "rb").read()
    pcm = raw[44:]; pcm = pcm[: len(pcm) // 4 * 4]
    a = array.array("h"); a.frombytes(pcm)
    if sys.byteorder == "big": a.byteswap()
    return a[0::2]


def dropouts(seg, run=8):
    """number of runs of >= run zero samples inside a sounding block"""
    n = r = 0
    for x in seg:
        if x == 0: r += 1
        else:
            if r >= run: n += 1
            r = 0
    return n


def analyze(mono, freqs, neigh=NEIGH):
    """-> amp and floor per tone and block, dropouts per block (only blocks that sound at all)"""
    window = [0.5 - 0.5 * math.cos(2 * math.pi * i / (BLOCK - 1)) for i in range(BLOCK)]
    amp = {f: [] for f in freqs}; floor = {f: [] for f in freqs}; drop = []
    for b in range(len(mono) // BLOCK):
        seg = mono[b * BLOCK:(b + 1) * BLOCK]
        if max(seg) - min(seg) < 20:
            continue
        drop.append(dropouts(seg))
        for f in freqs:
            amp[f].append(goertzel(seg, f, window))
            r = sorted(goertzel(seg, f + d, window) for d in neigh)
            floor[f].append((r[len(r) // 2 - 1] + r[len(r) // 2]) / 2)
    return {"amp": amp, "floor": floor, "drop": drop, "secs": len(mono) / RATE, "rawmax": max(max(mono), -min(mono)) if len(mono) else 0}


def loud_level(res, f):
    return max(res["amp"][f], default=0.0)


def present(res, f, loud):
    """blocks in which f stands out of its own block's floor and is a real fraction of the loud tone's level"""
    return sum(1 for a, fl in zip(res["amp"][f], res["floor"][f]) if a > STAND_OUT * fl and a > MIN_FRAC * loud)


def summary(res, freqs, loud_f):
    loud = loud_level(res, loud_f)
    return {"loud": round(loud, 1), "blocks": len(res["drop"]), "dropout_blocks": sum(1 for d in res["drop"] if d), "dropouts": sum(res["drop"]),
            "tones": {str(f): {"peak": round(max(res["amp"][f], default=0), 1), "floor_median": round(sorted(res["floor"][f])[len(res["floor"][f]) // 2], 1) if res["floor"][f] else 0,
                               "floor_max": round(max(res["floor"][f], default=0), 1),
                               "median": round(sorted(res["amp"][f])[len(res["amp"][f]) // 2], 1) if res["amp"][f] else 0,
                               "blocks_standing_out": present(res, f, loud)} for f in freqs}}


def muted_stream_not_forwarded(audit):
    """the hard proof, independent of any recording: the audit line of the muted domain says nothing was forwarded to the audio VM"""
    audit = audit or ""
    return "bad1" in audit and "muted=" in audit and "fwd=0" in audit
