package solutions.errant.horcrux

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ConsoleViewportTest {
    @Test fun resizeUsesEvenPixelsAndPreservesOrientation() {
        assertEquals(800 to 600, consoleViewport(801, 601))
        assertEquals(600 to 800, consoleViewport(601, 801))
    }

    @Test fun skipsUnavailableOrUnsupportedDimensions() {
        assertNull(consoleViewport(0, 800))
        assertNull(consoleViewport(800, 63))
        assertEquals(64 to 64, consoleViewport(64, 65))
    }
}
