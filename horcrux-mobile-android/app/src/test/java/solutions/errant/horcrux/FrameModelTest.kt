package solutions.errant.horcrux

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class FrameModelTest {
    private val blue = """{"draws":true,"text":"WORK","colour":"blue","name":"work","bg":"#1565c0","fg":"#ffffff","hide_picture":false,"line":"x"}"""

    @Test
    fun theLabelIsTextAndTheColoursName() {
        val f = FrameInfo.parse(blue)
        assertEquals("WORK  [blue]  work", f.barText())
        assertEquals(0xFF1565C0.toInt(), f.bg)
        assertFalse(f.hidePicture)
    }

    @Test
    fun aHostWithoutDomainsDrawsNothing() {
        val f = FrameInfo.parse("""{"draws":false,"text":"","colour":"","name":"","bg":"#5f6b7a","fg":"#ffffff","hide_picture":false}""")
        assertFalse(f.draws)
        assertEquals("", f.barText())
        val g = FrameGeometry.layout(f, 800, 600, 10, 40)
        assertEquals(FrameGeometry.Box(0, 0, 800, 600), g.picture)
    }

    @Test
    fun anythingUnreadableHidesThePicture() {
        for (bad in listOf("", "null", "[]", "{}", """{"draws":true}""", blue.replace("#1565c0", "red"), blue.replace("\"fg\":\"#ffffff\"", "\"fg\":\"\""))) {
            val f = FrameInfo.parse(bad)
            assertTrue(bad, f.draws && f.hidePicture)
            assertTrue(FrameGeometry.layout(f, 800, 600, 10, 40).hidden)
        }
    }

    @Test
    fun theNoDomainBarIsGreyAndSaysSo() {
        val f = FrameInfo.parse("""{"draws":true,"text":"NO DOMAIN LABEL","colour":"grey","name":"this VM is not a domain","bg":"#5f6b7a","fg":"#ffffff","hide_picture":false}""")
        assertEquals("NO DOMAIN LABEL  [grey]  this VM is not a domain", f.barText())
        assertFalse(f.hidePicture)
    }

    @Test
    fun thePictureLiesInsideTheBorderAndBelowTheBar() {
        val f = FrameInfo.parse(blue)
        val g = FrameGeometry.layout(f, 800, 600, 10, 40)
        assertEquals(FrameGeometry.Box(0, 0, 800, 40), g.bar)
        assertEquals(FrameGeometry.Box(10, 40, 790, 590), g.picture)
        assertFalse(g.hidden)
        val q = FrameGeometry.layout(f, 800, 600, 10, 40, extraTopPx = 100) // a question box above the picture
        assertEquals(140, q.picture.top)
    }

    @Test
    fun tinyOrNonsenseWindowsHideThePictureAndNeverOverflow() {
        val f = FrameInfo.parse(blue)
        for ((w, h) in listOf(0 to 0, 20 to 20, -5 to -5, 100 to 50, 50 to 2000)) assertTrue("$w x $h", FrameGeometry.layout(f, w, h, 10, 40).hidden)
        assertTrue(FrameGeometry.layout(f, 800, 600, 10, 40, extraTopPx = Int.MAX_VALUE).hidden)
        assertTrue(FrameGeometry.layout(f, 800, 600, Int.MAX_VALUE, 40).hidden)
    }

    @Test
    fun questionsAreParsedAndAnAnswerSaysWhatHappened() {
        val a = AskItem.parseAll("""[{"id":"0123456789abcdef","sentence":"WORK (work) would like to copy text to your clipboard? text, 3 characters","dir":"out","kind":"clipboard","summary":"s","preview":"abc","remaining_secs":120}]""")
        assertEquals(1, a.size)
        assertEquals("abc", a[0].preview)
        assertTrue(AskItem.parseAll("nonsense").isEmpty())
        assertNull(AskResult.notice("sent:delivered", "x"))
        assertEquals("Only the owner", AskResult.notice("only-owner", "Only the owner"))
        assertNotNull(AskResult.notice("failed:timeout", "x"))
        assertTrue(AskResult.notice("failed:timeout", "x")!!.contains("stays a no"))
    }
}
