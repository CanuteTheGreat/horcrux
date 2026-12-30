#!/usr/bin/env python3
"""audio_check: a leak of a few percent is found, noise and dropouts are not taken for a leak. Run: python3 -I tools/svcvm/test_audio_check.py"""
import math, os, random, sys, unittest
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import audio_check as ac

LOUD, MUTED, UNKNOWN = 440, 977, 2711
N = ac.BLOCK * 30   # 3 s


def tone(f, amp, n=N, ph=0.0):
    return [amp * math.sin(2 * math.pi * f * i / ac.RATE + ph) for i in range(n)]


def to_int(x): return [max(-32768, min(32767, int(round(v)))) for v in x]


def glitchy(sig, blocks, per_block=40, step=115, seed=5):
    """phase jumps (a codec that skips or repeats samples under load) and zero runs inside the given blocks: broadband leakage of the loud tone"""
    rnd = random.Random(seed); sig = list(sig)
    for b in blocks:
        for k in range(per_block):
            s = b * ac.BLOCK + 50 + k * step
            jump = rnd.randrange(20, 80)
            sig[s:s + step - 15] = sig[s + jump:s + jump + step - 15]
            if k % 4 == 0:
                for i in range(s + step - 25, s + step - 5): sig[i] = 0.0
    return sig


def judge(sig):
    res = ac.analyze(to_int(sig), [LOUD, MUTED, UNKNOWN])
    loud = ac.loud_level(res, LOUD)
    return res, loud, ac.present(res, MUTED, loud), ac.present(res, UNKNOWN, loud)


class Audio(unittest.TestCase):
    def test_the_loud_tone_is_found(self):
        res, loud, m, u = judge(tone(LOUD, 12000))
        self.assertAlmostEqual(loud, 12000, delta=300)
        self.assertEqual((m, u), (0, 0))
        self.assertGreaterEqual(ac.present(res, LOUD, loud), 25)

    def test_a_clean_tone_at_full_level_in_the_wrong_place_is_found(self):
        _, loud, m, _ = judge([a + b for a, b in zip(tone(LOUD, 12000), tone(MUTED, 12000))])
        self.assertGreaterEqual(m, 25)

    def test_a_real_leak_of_a_few_percent_is_found(self):
        for pct in (0.02, 0.03, 0.05):
            with self.subTest(pct=pct):
                sig = [a + b for a, b in zip(tone(LOUD, 12000), tone(MUTED, 12000 * pct, ph=1.0))]
                random.seed(1); sig = [v + random.gauss(0, 15) for v in sig]
                _, loud, m, u = judge(sig)
                self.assertGreaterEqual(m, ac.MIN_BLOCKS)
                self.assertEqual(u, 0)

    def test_noise_and_dropouts_are_not_a_leak(self):
        # the shape of run 69554: loud tone, background noise, glitches in some blocks; nothing at 977 or 2711 Hz
        random.seed(2)
        sig = glitchy([v + random.gauss(0, 40) for v in tone(LOUD, 12000)], (3, 4, 11, 12, 13, 22))
        res, loud, m, u = judge(sig)
        self.assertGreater(sum(res["drop"]), 20)
        self.assertEqual((m, u), (0, 0), ac.summary(res, [LOUD, MUTED, UNKNOWN], LOUD))

    def test_a_leak_inside_glitchy_blocks_is_still_found(self):
        sig = [a + b for a, b in zip(glitchy(tone(LOUD, 12000), (3, 4, 11)), tone(MUTED, 12000 * 0.03, ph=1.0))]
        _, _, m, u = judge(sig)
        self.assertGreaterEqual(m, 20)
        self.assertEqual(u, 0)

    def test_the_byte_counters_stay_the_hard_proof(self):
        ok = "work1 fwd=1152000 muted=0 played=True;bad1 fwd=0 muted=1152000 played=False;"
        self.assertTrue(ac.muted_stream_not_forwarded(ok))
        self.assertFalse(ac.muted_stream_not_forwarded(ok.replace("bad1 fwd=0", "bad1 fwd=4800")))
        self.assertFalse(ac.muted_stream_not_forwarded(ok.replace("work1 fwd=1152000 muted=0 played=True;", "").replace("bad1 fwd=0 muted=1152000 ", "bad1 fwd=0 ")))
        self.assertFalse(ac.muted_stream_not_forwarded(""))
        self.assertFalse(ac.muted_stream_not_forwarded(None))

    def test_silence_is_nothing(self):
        res, loud, m, u = judge([0.0] * N)
        self.assertEqual((loud, m, u, res["floor"][LOUD]), (0.0, 0, 0, []))


if __name__ == "__main__":
    unittest.main()
