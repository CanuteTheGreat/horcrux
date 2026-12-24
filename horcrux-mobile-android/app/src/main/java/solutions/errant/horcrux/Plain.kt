package solutions.errant.horcrux

/** What went wrong, in terms the sign-in screen can say in plain words. */
enum class Problem { UNREACHABLE, WRONG_LOGIN, NOT_ALLOWED, TOO_MANY, OTHER }

/**
 * Sorts the core's failure text (it carries HTTP statuses and transport errors) into a few
 * problems a person understands. The raw text stays available under "Details".
 */
fun classify(reason: String): Problem {
    val r = reason.lowercase()
    return when {
        Regex("login refused: 401|\\b401\\b.*unauthor|invalid (credentials|password)|wrong (user|password)").containsMatchIn(r) -> Problem.WRONG_LOGIN
        Regex("login refused: 403|\\b403\\b").containsMatchIn(r) -> Problem.NOT_ALLOWED
        Regex("login refused: 429|\\b429\\b|too many").containsMatchIn(r) -> Problem.TOO_MANY
        Regex("error sending request|timed out|timeout|connection (reset|refused|closed|error)|connect error|unreachable|broken pipe|dns|no route|did not answer|nothing answered").containsMatchIn(r) -> Problem.UNREACHABLE
        else -> Problem.OTHER
    }
}
