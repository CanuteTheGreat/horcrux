package solutions.errant.horcrux

import org.json.JSONArray
import org.json.JSONObject

/**
 * What the app draws around the guest's picture (Occlumency frames): the label bar and the frame. It comes from the core
 * (`Session.frameJson()`, built from the node's signed record); the app only draws it. The colour is the fixed palette's entry for the
 * level's NAME, the label is text AND the colour's name, and a record that is missing or wrong hides the picture.
 */
data class FrameInfo(
    val draws: Boolean,
    val text: String,
    val colour: String,
    val name: String,
    val bg: Int,
    val fg: Int,
    val hidePicture: Boolean,
) {
    /** "WORK  [blue]  work": text and the colour's name, never colour alone. */
    fun barText(): String = if (!draws) "" else "$text  [$colour]  $name"

    companion object {
        /** Nothing to draw (a host without domains): the picture is the whole screen. */
        val NONE = FrameInfo(false, "", "", "", 0, 0, false)

        /** The core's answer could not be read: fail closed, red, picture hidden. */
        val UNREADABLE = FrameInfo(true, "LABEL UNAVAILABLE", "red", "picture hidden", 0xFFC62828.toInt(), 0xFFFFFFFF.toInt(), true)

        private fun colour(s: String?): Int? {
            if (s == null || !Regex("#[0-9a-fA-F]{6}").matches(s)) return null
            return (0xFF000000L or s.substring(1).toLong(16)).toInt()
        }

        fun parse(json: String): FrameInfo = try {
            val j = JSONObject(json)
            if (!j.getBoolean("draws")) NONE
            else FrameInfo(
                true, j.getString("text"), j.getString("colour"), j.getString("name"),
                colour(j.optString("bg")) ?: return UNREADABLE, colour(j.optString("fg")) ?: return UNREADABLE,
                j.getBoolean("hide_picture"),
            )
        } catch (_: Exception) {
            UNREADABLE
        }
    }
}

/** Where things go in a window of `w` x `h` px: the picture only ever gets [picture], inside the border and below the bar. */
object FrameGeometry {
    data class Box(val left: Int, val top: Int, val right: Int, val bottom: Int) {
        val width get() = right - left
        val height get() = bottom - top
    }

    data class Layout(val bar: Box, val picture: Box, val border: Int, val hidden: Boolean)

    /** Nothing smaller than this is a picture (the bar and border would be all there is). */
    const val MIN_PICTURE_PX = 48

    fun layout(f: FrameInfo, w: Int, h: Int, borderPx: Int, barPx: Int, extraTopPx: Int = 0): Layout {
        val b = if (f.draws) borderPx.coerceAtLeast(0) else 0
        val bar = if (f.draws) barPx.coerceAtLeast(0).coerceAtMost(h.coerceAtLeast(0)) else 0
        val top = (bar.toLong() + extraTopPx.coerceAtLeast(0)).coerceAtMost(Int.MAX_VALUE.toLong()).toInt()
        val pic = Box(b, top, w - b, h - b)
        val hidden = f.hidePicture || pic.width < MIN_PICTURE_PX || pic.height < MIN_PICTURE_PX
        return Layout(Box(0, 0, w.coerceAtLeast(0), bar), if (hidden) Box(0, 0, 0, 0) else pic, b, hidden)
    }
}

/** One question of the node, as the core's queue hands it over (`Session.asksJson`). */
data class AskItem(val id: String, val sentence: String, val preview: String, val remainingSecs: Long) {
    companion object {
        fun parseAll(json: String): List<AskItem> = try {
            val a = JSONArray(json)
            (0 until a.length()).map {
                val o = a.getJSONObject(it)
                AskItem(o.getString("id"), o.getString("sentence"), o.optString("preview"), o.optLong("remaining_secs"))
            }
        } catch (_: Exception) {
            emptyList()
        }
    }
}

/** The text after the user's click, from `Node.answerAsk`'s result. */
object AskResult {
    /** Null when there is nothing to tell (the node took the answer). */
    fun notice(result: String, onlyOwnerText: String): String? = when {
        result.startsWith("sent:") -> null
        result == "only-owner" -> onlyOwnerText
        result.startsWith("failed:") -> "The answer was not delivered (${result.removePrefix("failed:")}); it stays a no."
        else -> "The answer was not delivered; it stays a no."
    }
}
