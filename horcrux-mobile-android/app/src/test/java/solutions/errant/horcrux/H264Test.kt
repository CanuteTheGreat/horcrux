package solutions.errant.horcrux

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class H264Test {
    private fun b(vararg x: Int) = ByteArray(x.size) { x[it].toByte() }

    @Test
    fun splitsAnnexBWithThreeAndFourByteStartCodes() {
        val au = b(0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9, 9)
        val n = H264.nals(au)
        assertEquals(3, n.size)
        assertEquals(0x67, n[0][0].toInt())
        assertEquals(3, n[0].size)
        assertEquals(0x68, n[1][0].toInt())
        assertTrue(H264.hasIdr(au))
        assertFalse(H264.hasIdr(b(0, 0, 1, 0x41, 5)))
        assertNull(H264.nal(b(0, 0, 1, 0x41, 5), 7))
    }

    @Test
    fun spsSizeOfABaselineStream() {
        // x264 baseline SPS for 1280x720 (profile 66, level 31, no cropping needed)
        // seq_parameter_set_id 0, log2_max_frame_num 4, poc type 2, 1 ref frame,
        // 80x45 macroblocks, frame_mbs_only, direct_8x8, no cropping, VUI off
        val sps = spsBits(66, 80, 45)
        assertEquals(1280 to 720, H264.spsSize(sps))
    }

    /** A minimal SPS bitstream (baseline) with the given macroblock grid. */
    private fun spsBits(profile: Int, wMbs: Int, hMbs: Int): ByteArray {
        val bits = StringBuilder()
        fun u(v: Int, n: Int) { for (i in n - 1 downTo 0) bits.append(if ((v shr i) and 1 == 1) '1' else '0') }
        fun ue(v: Int) { val x = v + 1; val n = 32 - Integer.numberOfLeadingZeros(x); repeat(n - 1) { bits.append('0') }; u(x, n) }
        u(0x67, 8); u(profile, 8); u(0, 8); u(31, 8)
        ue(0) // sps id
        ue(0) // log2_max_frame_num - 4
        ue(2) // poc type 2
        ue(1) // num_ref_frames
        u(0, 1) // gaps
        ue(wMbs - 1); ue(hMbs - 1)
        u(1, 1) // frame_mbs_only
        u(1, 1) // direct_8x8
        u(0, 1) // cropping
        u(0, 1) // vui
        u(1, 1) // stop bit
        while (bits.length % 8 != 0) bits.append('0')
        return ByteArray(bits.length / 8) { i -> bits.substring(i * 8, i * 8 + 8).toInt(2).toByte() }
    }
}
