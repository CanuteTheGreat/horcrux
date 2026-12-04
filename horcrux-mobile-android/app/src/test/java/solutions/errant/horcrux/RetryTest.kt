package solutions.errant.horcrux

import uniffi.horcrux_console_ffi.ConsoleException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class RetryTest {
    private fun failed(why: String) = ConsoleException.Failed(why)

    @Test fun networkTroubleIsTransient() {
        assertTrue(failed("login: error sending request for url (https://10.0.2.2:8006/api/auth/login)").isTransient())
        assertTrue(failed("operation timed out").isTransient())
    }

    @Test fun nodeAnswersAreNotTransient() {
        assertFalse(failed("login failed: 401 invalid credentials").isTransient())
        assertFalse(failed("VM not found").isTransient())
    }

    @Test fun retriesATransientFailureThenSucceeds() {
        var calls = 0
        val seen = ArrayList<Int>()
        val r = retrying(attempts = 4, onRetry = { i, _ -> seen.add(i) }) {
            calls++
            if (calls < 3) throw failed("error sending request")
            "ok"
        }
        assertEquals("ok", r)
        assertEquals(3, calls)
        assertEquals(listOf(1, 2), seen)
    }

    @Test fun givesUpAfterTheLastAttempt() {
        var calls = 0
        try {
            retrying<String>(attempts = 2) { calls++; throw failed("timed out") }
            fail("expected the failure")
        } catch (e: ConsoleException) {
            assertEquals(2, calls)
        }
    }

    @Test fun doesNotRetryAnAnswerOfTheNode() {
        var calls = 0
        try {
            retrying<String> { calls++; throw failed("login failed: 401") }
            fail("expected the failure")
        } catch (e: ConsoleException) {
            assertEquals(1, calls)
        }
    }
}
