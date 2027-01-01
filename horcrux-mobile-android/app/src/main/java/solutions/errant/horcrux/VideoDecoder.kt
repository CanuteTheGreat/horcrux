package solutions.errant.horcrux

import android.media.MediaCodec
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import android.view.Surface
import java.nio.ByteBuffer
import java.util.concurrent.LinkedBlockingDeque
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

/**
 * Hardware H.264 decode (MediaCodec) straight into the console's Surface,
 * set up for low latency: no reordering buffer is waited for, the codec gets
 * the low-latency and realtime hints, a frame is rendered as soon as it
 * leaves the decoder, and a backlog is dropped up to the next keyframe.
 */
class VideoDecoder(
    private val surface: Surface,
    private val onSize: (Int, Int) -> Unit,
    private val onFrame: (decodeUs: Long) -> Unit,
    private val wantKeyframe: () -> Unit,
    /** true once the picture has stood still for STALL_NOTICE_MS while frames wait (the user is told); false at the next picture. */
    private val onStall: (Boolean) -> Unit = {},
) {
    private class Au(val data: ByteArray, val atUs: Long, val key: Boolean)

    private val queue = LinkedBlockingDeque<Au>()
    @Volatile private var running = true
    private var codec: MediaCodec? = null
    // The worker thread. After the guest picture size changed the decoder froze for good with no log
    // line and `restarts` 0 (runs 17333, 17946: decoded stuck, every later frame dropped), so neither the
    // stall check below (it runs on the worker and needs input in flight) nor a try/catch saw it. The
    // worker therefore stamps PROGRESS (an access unit taken in, a frame out, nothing to do) and `feed`
    // abandons a worker that made none for WEDGE_MS while access units wait: new worker, new codec.
    @Volatile private var gen = 0
    @Volatile private var beat = System.nanoTime()
    // Patience: a software decoder on a starved machine takes seconds per frame (run 18435: a 3 s limit restarted the
    // codec 22 times, 2 of them recovered a picture, and every restart made it slower). So 10 s, and the limit
    // doubles (to 40 s) after each restart that did not bring a picture back, and returns on the next picture.
    @Volatile private var wedgeMs = WEDGE_MS
    @Volatile private var stallShown = false
    // The stall check backs off the same way (run 73869: a loaded host, input buffers full, 19 restarts in 13 minutes,
    // each new codec slower to start than the last): the limit doubles after a restart that brought no picture and
    // returns on the next picture. After FALLBACK_AFTER restarts in a row without one, the decoder is replaced by
    // another H.264 decoder of the device (a software one when the failing one was hardware) and the log says so.
    @Volatile private var stallMs = STALL_MS
    @Volatile private var restartsWithoutPicture = 0
    private val failedDecoders = HashSet<String>()
    @Volatile private var forcedDecoder: String? = null
    // the parameter sets last seen: a keyframe that arrives without them can still start a fresh codec
    private var lastSps: ByteArray? = null
    private var lastPps: ByteArray? = null
    private var lastKeyframeAsk = 0L
    private var thread = newWorker()
    /** Workers abandoned because they sat in a codec call for good. */
    val wedges = AtomicLong()
    val received = AtomicLong()
    val decoded = AtomicLong()
    val dropped = AtomicLong()
    /** How often a codec that took input but produced no frame was restarted. */
    val restarts = AtomicLong()
    // nanoTime of the oldest input the codec has not answered with a frame yet (0: none)
    private var pendingSince = 0L
    // what the codec last answered: the evidence a restart logs
    private var lastOut = Int.MIN_VALUE
    private var lastIn = Int.MIN_VALUE
    private var inputsSinceOutput = 0
    // picture size the codec was configured for: a keyframe with another SPS size (the console area was resized) gets a fresh codec
    private var cfgW = 0
    private var cfgH = 0
    var codecName: String = ""
        private set

    private fun newWorker(): Thread {
        val g = gen
        beat = System.nanoTime()
        return Thread({ run(g) }, "horcrux-video").apply { start() }
    }

    @Synchronized private fun abandonWedgedWorker() {
        if (!running || System.nanoTime() - beat < wedgeMs * 1_000_000) return
        Log.w(TAG, "decoder made no progress for ${(System.nanoTime() - beat) / 1_000_000} ms (codec=$codecName " +
            "cfg=${cfgW}x$cfgH queued=${queue.size} last_input_buffer=$lastIn last_output_dequeue=$lastOut " +
            "inputs_unanswered=$inputsSinceOutput pending=${pendingSince != 0L} thread_state=${thread.state} " +
            "received=${received.get()} decoded=${decoded.get()} dropped=${dropped.get()}): new worker, new codec")
        val old = codec
        val oldThread = thread
        gen++                      // the old worker ends the moment its call returns, touching nothing
        codec = null
        pendingSince = 0L
        inputsSinceOutput = 0
        wedges.incrementAndGet()
        restarts.incrementAndGet()
        wedgeMs = minOf(wedgeMs * 2, WEDGE_MAX_MS)
        dropped.addAndGet(queue.size.toLong())
        queue.clear()
        // stop/release can block as well: never on the caller's thread
        Thread({
            try { old?.stop() } catch (_: Exception) {}
            try { old?.release() } catch (_: Exception) {}
        }, "horcrux-video-release").apply { isDaemon = true; start() }
        oldThread.interrupt()
        thread = newWorker()
        lastKeyframeAsk = 0L
        askKeyframe()
    }

    /** Ask the node for a keyframe, at most every KEYFRAME_ASK_MS (a decoder without a codec asks for every unit it drops). */
    private fun askKeyframe() {
        val now = System.nanoTime()
        if (lastKeyframeAsk != 0L && now - lastKeyframeAsk < KEYFRAME_ASK_MS * 1_000_000) return
        lastKeyframeAsk = now
        wantKeyframe()
    }

    fun feed(au: ByteArray) {
        received.incrementAndGet()
        if (queue.isNotEmpty() && System.nanoTime() - beat > STALL_NOTICE_MS * 1_000_000 && !stallShown) {
            stallShown = true
            onStall(true)
        }
        if (queue.isNotEmpty() && System.nanoTime() - beat > wedgeMs * 1_000_000) abandonWedgedWorker()
        val key = H264.hasIdr(au)
        // more than a few frames behind: drop to the newest keyframe, or ask for one
        if (queue.size > MAX_BACKLOG) {
            if (key) {
                dropped.addAndGet(queue.size.toLong())
                queue.clear()
            } else {
                dropped.incrementAndGet()
                askKeyframe()
                return
            }
        }
        queue.offer(Au(au, System.nanoTime() / 1000, key))
    }

    @Synchronized fun close() {
        running = false
        gen++
        thread.interrupt()
        thread.join(1000)
    }

    private fun configure(au: Au): MediaCodec? {
        H264.nal(au.data, 7)?.let { lastSps = it }
        H264.nal(au.data, 8)?.let { lastPps = it }
        val sps = lastSps
        val pps = lastPps
        if (sps == null || pps == null) {
            Log.w(TAG, "keyframe without SPS/PPS (sps=${sps != null} pps=${pps != null}): no codec yet, asking for another")
            askKeyframe()
            return null
        }
        val (w, h) = H264.spsSize(sps) ?: (1920 to 1080)
        val f = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h)
        f.setByteBuffer("csd-0", ByteBuffer.wrap(START + sps))
        f.setByteBuffer("csd-1", ByteBuffer.wrap(START + pps))
        f.setInteger(MediaFormat.KEY_PRIORITY, 0)
        if (Build.VERSION.SDK_INT >= 30) f.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
        // vendor low-latency switches; unknown keys are ignored by other codecs
        f.setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
        f.setInteger("vendor.low-latency.enable", 1)
        f.setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
        val name = forcedDecoder?.takeIf { it !in failedDecoders }
            ?: MediaCodecList(MediaCodecList.REGULAR_CODECS).findDecoderForFormat(f)
            ?: return null.also { Log.e(TAG, "no H.264 decoder for ${w}x$h") }
        val c = MediaCodec.createByCodecName(name)
        c.configure(f, surface, null, 0)
        c.start()
        codecName = name
        cfgW = w
        cfgH = h
        Log.i(TAG, "decoder $name ${w}x$h")
        onSize(w, h)
        return c
    }

    private fun run(g: Int) {
        val info = MediaCodec.BufferInfo()
        try {
            while (running && gen == g) {
              try {
                val au = queue.poll(20, TimeUnit.MILLISECONDS)
                if (au == null) beat = System.nanoTime()   // idle is not wedged
                var c = codec
                if (au != null) {
                    if (c != null && au.key && sizeChanged(au)) {
                        // a mid-stream resolution change: do not lean on the codec's own format-change path (the emulator's codec can hang in it for good)
                        Log.i(TAG, "picture size changed from ${cfgW}x$cfgH: new codec")
                        dropCodec()
                        c = null
                    }
                    if (c == null) {
                        if (!au.key) { beat = System.nanoTime(); askKeyframe(); continue }
                        c = configure(au) ?: continue
                        if (gen != g) { try { c.release() } catch (_: Exception) {}; return }
                        codec = c
                    }
                    var idx = c.dequeueInputBuffer(20_000)
                    if (gen != g) return
                    lastIn = idx
                    while (idx < 0 && running && gen == g && !stalled()) {
                        drain(c, info)
                        idx = c.dequeueInputBuffer(5_000)
                        if (gen != g) return
                        lastIn = idx
                    }
                    if (stalled()) { restart(); continue }
                    if (idx >= 0) {
                        val buf = c.getInputBuffer(idx)!!
                        buf.clear()
                        if (au.data.size > buf.capacity()) {
                            c.queueInputBuffer(idx, 0, 0, au.atUs, 0)
                            askKeyframe()
                        } else {
                            buf.put(au.data)
                            c.queueInputBuffer(idx, 0, au.data.size, au.atUs, 0)
                            if (gen != g) return
                            beat = System.nanoTime()
                            if (pendingSince == 0L) pendingSince = System.nanoTime()
                            inputsSinceOutput++
                        }
                    }
                }
                if (c != null) drain(c, info)
                if (gen != g) return
                if (stalled()) restart()
              } catch (e: InterruptedException) {
                throw e
              } catch (e: Exception) {
                if (gen != g) return
                // a codec error (IllegalState, CodecException) must not end the decoder for good: start over from the next keyframe
                Log.e(TAG, "decoder error, starting a new codec", e)
                restarts.incrementAndGet()
                dropCodec()
                dropped.addAndGet(queue.size.toLong())
                queue.clear()
                askKeyframe()
                Thread.sleep(100)
              }
            }
        } catch (_: InterruptedException) {
        } catch (e: Exception) {
            Log.e(TAG, "decoder failed", e)
        } finally {
            // an abandoned worker's codec was handed to the release thread; only the current worker owns it
            if (gen == g) {
                try { codec?.stop() } catch (_: Exception) {}
                try { codec?.release() } catch (_: Exception) {}
                codec = null
            }
        }
    }

    /**
     * A hardware or emulated codec can hang (a starved emulator host, a driver
     * fault): frames go in, nothing comes out, and the picture freezes for good
     * while the session itself is fine. Input unanswered for STALL_MS means: throw
     * the codec away, drop the queue and ask for a fresh keyframe.
     */
    private fun stalled() = pendingSince != 0L && System.nanoTime() - pendingSince > stallMs * 1_000_000

    private fun sizeChanged(au: Au): Boolean {
        val sps = H264.nal(au.data, 7) ?: return false
        val (w, h) = H264.spsSize(sps) ?: return false
        return w != cfgW || h != cfgH
    }

    private fun dropCodec() {
        try { codec?.stop() } catch (_: Exception) {}
        try { codec?.release() } catch (_: Exception) {}
        codec = null
        pendingSince = 0L
        inputsSinceOutput = 0
    }

    private fun restart() {
        val waited = if (pendingSince == 0L) 0 else (System.nanoTime() - pendingSince) / 1_000_000
        Log.w(TAG, "decoder stalled: codec=$codecName waited=${waited}ms inputs_unanswered=$inputsSinceOutput " +
            "queued=${queue.size} last_input_buffer=$lastIn last_output_dequeue=$lastOut surface_valid=${surface.isValid} " +
            "received=${received.get()} decoded=${decoded.get()} dropped=${dropped.get()} restarts_so_far=${restarts.get()} " +
            "without_picture=${restartsWithoutPicture + 1} limit=${stallMs}ms: restarting it")
        restarts.incrementAndGet()
        restartsWithoutPicture++
        stallMs = minOf(stallMs * 2, STALL_MAX_MS)
        if (restartsWithoutPicture >= FALLBACK_AFTER) switchDecoder()
        try { codec?.stop() } catch (_: Exception) {}
        try { codec?.release() } catch (_: Exception) {}
        codec = null
        pendingSince = 0L
        inputsSinceOutput = 0
        dropped.addAndGet(queue.size.toLong())
        queue.clear()
        lastKeyframeAsk = 0L
        askKeyframe()
    }

    /** The decoder did not recover after FALLBACK_AFTER restarts: the next codec is another H.264 decoder of the device. */
    private fun switchDecoder() {
        val bad = codecName
        if (bad.isNotEmpty()) failedDecoders.add(bad)
        val infos = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.filter { i ->
            !i.isEncoder && i.name !in failedDecoders && i.supportedTypes.any { it.equals(MediaFormat.MIMETYPE_VIDEO_AVC, true) }
        }
        val badSoftware = bad.startsWith("c2.android.") || bad.startsWith("OMX.google.")
        // a software decoder when the failing one is a hardware one, else whatever is left
        val next = (if (badSoftware) null else infos.firstOrNull { isSoftware(it) }) ?: infos.firstOrNull()
        restartsWithoutPicture = 0
        if (next == null) {
            failedDecoders.clear()
            forcedDecoder = null
            Log.w(TAG, "decoder $bad did not recover after $FALLBACK_AFTER restarts and the device has no other H.264 decoder: staying with it")
            return
        }
        forcedDecoder = next.name
        Log.w(TAG, "decoder $bad did not recover after $FALLBACK_AFTER restarts: switching to ${next.name} (${if (isSoftware(next)) "software" else "hardware"})")
    }

    private fun isSoftware(i: android.media.MediaCodecInfo) =
        if (Build.VERSION.SDK_INT >= 29) i.isSoftwareOnly else i.name.startsWith("OMX.google.") || i.name.startsWith("c2.android.")

    private fun drain(c: MediaCodec, info: MediaCodec.BufferInfo) {
        while (true) {
            val o = c.dequeueOutputBuffer(info, 0)
            lastOut = o
            when {
                o >= 0 -> {
                    c.releaseOutputBuffer(o, true)
                    pendingSince = 0L
                    inputsSinceOutput = 0
                    decoded.incrementAndGet()
                    beat = System.nanoTime()
                    wedgeMs = WEDGE_MS
                    stallMs = STALL_MS
                    restartsWithoutPicture = 0
                    if (stallShown) { stallShown = false; onStall(false) }
                    onFrame(System.nanoTime() / 1000 - info.presentationTimeUs)
                }
                o == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                    val f = c.outputFormat
                    val w = if (f.containsKey("crop-right")) f.getInteger("crop-right") - f.getInteger("crop-left") + 1 else f.getInteger(MediaFormat.KEY_WIDTH)
                    val h = if (f.containsKey("crop-bottom")) f.getInteger("crop-bottom") - f.getInteger("crop-top") + 1 else f.getInteger(MediaFormat.KEY_HEIGHT)
                    onSize(w, h)
                }
                else -> return
            }
        }
    }

    companion object {
        private const val TAG = "HorcruxVideo"
        private const val MAX_BACKLOG = 6
        private const val STALL_MS = 4000L
        private const val STALL_MAX_MS = 32_000L
        /** restarts in a row without a picture before another decoder is tried */
        private const val FALLBACK_AFTER = 3
        private const val KEYFRAME_ASK_MS = 500L
        private const val WEDGE_MS = 10_000L
        private const val WEDGE_MAX_MS = 40_000L
        /** a user never stares at a frozen picture without a word on the screen */
        private const val STALL_NOTICE_MS = 3_000L
        private val START = byteArrayOf(0, 0, 0, 1)
    }
}

/** Just enough H.264 Annex B parsing for setting up the decoder. */
object H264 {
    /** NAL units (without start codes). */
    fun nals(b: ByteArray): List<ByteArray> {
        val out = ArrayList<ByteArray>()
        var i = 0
        var start = -1
        while (i + 3 <= b.size) {
            val sc3 = b[i] == 0.toByte() && b[i + 1] == 0.toByte() && b[i + 2] == 1.toByte()
            if (sc3) {
                if (start >= 0) {
                    var end = i
                    if (end > start && b[end - 1] == 0.toByte()) end--
                    out.add(b.copyOfRange(start, end))
                }
                i += 3
                start = i
            } else i++
        }
        if (start in 0 until b.size) out.add(b.copyOfRange(start, b.size))
        return out
    }

    fun nal(b: ByteArray, type: Int): ByteArray? = nals(b).firstOrNull { it.isNotEmpty() && (it[0].toInt() and 0x1f) == type }
    fun hasIdr(b: ByteArray): Boolean = nals(b).any { it.isNotEmpty() && (it[0].toInt() and 0x1f).let { t -> t == 5 || t == 7 } }

    private class Bits(nal: ByteArray) {
        // emulation prevention bytes removed
        private val d: ByteArray = run {
            val o = java.io.ByteArrayOutputStream()
            var zeros = 0
            for (x in nal) {
                if (zeros >= 2 && x == 3.toByte()) { zeros = 0; continue }
                o.write(x.toInt())
                zeros = if (x == 0.toByte()) zeros + 1 else 0
            }
            o.toByteArray()
        }
        private var pos = 0
        fun bit(): Int { val v = (d[pos shr 3].toInt() shr (7 - (pos and 7))) and 1; pos++; return v }
        fun bits(n: Int): Int { var v = 0; repeat(n) { v = (v shl 1) or bit() }; return v }
        fun ue(): Int { var z = 0; while (bit() == 0) z++; return (1 shl z) - 1 + bits(z) }
        fun se(): Int { val k = ue(); return if (k and 1 == 1) (k + 1) / 2 else -(k / 2) }
    }

    /** Picture size from an SPS (frame cropping applied). */
    fun spsSize(sps: ByteArray): Pair<Int, Int>? = try {
        val r = Bits(sps)
        r.bits(8)
        val profile = r.bits(8); r.bits(8); r.bits(8); r.ue()
        var chroma = 1
        if (profile in setOf(100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135)) {
            chroma = r.ue()
            if (chroma == 3) r.bit()
            r.ue(); r.ue(); r.bit()
            if (r.bit() == 1) {
                for (i in 0 until if (chroma != 3) 8 else 12) {
                    if (r.bit() == 1) {
                        var last = 8; var next = 8
                        for (j in 0 until if (i < 6) 16 else 64) {
                            if (next != 0) next = (last + r.se() + 256) % 256
                            last = if (next == 0) last else next
                        }
                    }
                }
            }
        }
        r.ue()
        when (r.ue()) {
            0 -> r.ue()
            1 -> { r.bit(); r.se(); r.se(); repeat(r.ue()) { r.se() } }
        }
        r.ue(); r.bit()
        val wMbs = r.ue() + 1
        val hMapUnits = r.ue() + 1
        val frameMbsOnly = r.bit()
        if (frameMbsOnly == 0) r.bit()
        r.bit()
        var w = wMbs * 16
        var h = (2 - frameMbsOnly) * hMapUnits * 16
        if (r.bit() == 1) {
            val l = r.ue(); val rr = r.ue(); val t = r.ue(); val b = r.ue()
            val cx = if (chroma == 0) 1 else if (chroma == 3) 1 else 2
            val cy = (if (chroma == 1) 2 else 1) * (2 - frameMbsOnly)
            w -= (l + rr) * cx; h -= (t + b) * cy
        }
        w to h
    } catch (_: Exception) {
        null
    }
}
