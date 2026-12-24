package solutions.errant.horcrux

import org.junit.Assert.assertEquals
import org.junit.Test

class PlainTest {
    @Test fun wrongPasswordIsSaidSo() {
        assertEquals(Problem.WRONG_LOGIN, classify("login refused: 401 Unauthorized {\"error\":\"bad credentials\"}"))
    }

    @Test fun forbiddenAndRateLimit() {
        assertEquals(Problem.NOT_ALLOWED, classify("login refused: 403 Forbidden {}"))
        assertEquals(Problem.TOO_MANY, classify("login refused: 429 Too Many Requests {}"))
    }

    @Test fun networkTroubleIsUnreachable() {
        for (m in listOf("login: error sending request for url (https://192.0.2.1:8006/api/auth/login)", "connection refused", "operation timed out", "dns error: failed to lookup address"))
            assertEquals(m, Problem.UNREACHABLE, classify(m))
    }

    @Test fun anythingElseKeepsItsText() {
        assertEquals(Problem.OTHER, classify("login answer has no ticket"))
    }

    @Test fun serverNamesShowWithoutSchemeOrStandardPort() {
        assertEquals("192.168.1.20", displayHost("https://192.168.1.20"))
        assertEquals("192.168.1.20", displayHost("https://192.168.1.20:443"))
        assertEquals("host:8006", displayHost("https://host:8006"))
        assertEquals("[fd00::1]:8006", displayHost("https://[fd00::1]:8006/"))
        assertEquals("host", displayHost("host"))
    }
}
