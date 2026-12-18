package solutions.errant.horcrux

/** The console resize protocol accepts even pixel dimensions of at least 64 × 64. */
internal fun consoleViewport(width: Int, height: Int): Pair<Int, Int>? {
    if (width < 64 || height < 64) return null
    return (width and 1.inv()) to (height and 1.inv())
}
