package solutions.errant.horcrux

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import android.util.Log
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

/**
 * The guest's audio: Opus packets (48 kHz) decoded by the platform's Opus
 * decoder into a low-latency AudioTrack. A backlog beyond a few packets is
 * dropped, so audio stays close to the picture.
 */
class AudioPlayer {
    private val queue = LinkedBlockingQueue<ByteArray>()
    @Volatile private var running = true
    private val thread = Thread(::run, "horcrux-audio").apply { start() }

    fun feed(packet: ByteArray) {
        if (queue.size > MAX_BACKLOG) queue.clear()
        queue.offer(packet)
    }

    fun close() {
        running = false
        thread.interrupt()
        thread.join(1000)
    }

    private fun run() {
        var codec: MediaCodec? = null
        var track: AudioTrack? = null
        try {
            val f = MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_OPUS, RATE, CHANNELS)
            val head = ByteBuffer.allocate(19).order(ByteOrder.LITTLE_ENDIAN)
            head.put("OpusHead".toByteArray()).put(1).put(CHANNELS.toByte()).putShort(0).putInt(RATE).putShort(0).put(0)
            head.flip()
            f.setByteBuffer("csd-0", head)
            f.setByteBuffer("csd-1", ByteBuffer.allocate(8).order(ByteOrder.nativeOrder()).putLong(0).flip() as ByteBuffer)
            f.setByteBuffer("csd-2", ByteBuffer.allocate(8).order(ByteOrder.nativeOrder()).putLong(80_000_000).flip() as ByteBuffer)
            codec = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_AUDIO_OPUS)
            codec.configure(f, null, null, 0)
            codec.start()
            val min = AudioTrack.getMinBufferSize(RATE, AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_16BIT)
            track = AudioTrack.Builder()
                .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).setContentType(AudioAttributes.CONTENT_TYPE_MOVIE).build())
                .setAudioFormat(AudioFormat.Builder().setSampleRate(RATE).setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).setEncoding(AudioFormat.ENCODING_PCM_16BIT).build())
                .setBufferSizeInBytes(min * 2)
                .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                .build()
            track.play()
            val info = MediaCodec.BufferInfo()
            var pts = 0L
            while (running) {
                val p = queue.poll(50, TimeUnit.MILLISECONDS) ?: continue
                val i = codec.dequeueInputBuffer(10_000)
                if (i >= 0) {
                    val b = codec.getInputBuffer(i)!!
                    b.clear()
                    if (p.size <= b.capacity()) {
                        b.put(p)
                        codec.queueInputBuffer(i, 0, p.size, pts, 0)
                        pts += 20_000
                    } else codec.queueInputBuffer(i, 0, 0, pts, 0)
                }
                while (true) {
                    val o = codec.dequeueOutputBuffer(info, 0)
                    if (o < 0) break
                    val out = codec.getOutputBuffer(o)!!
                    val pcm = ByteArray(info.size)
                    out.position(info.offset); out.get(pcm)
                    codec.releaseOutputBuffer(o, false)
                    track.write(pcm, 0, pcm.size, AudioTrack.WRITE_NON_BLOCKING)
                }
            }
        } catch (_: InterruptedException) {
        } catch (e: Exception) {
            Log.w("HorcruxAudio", "audio off: $e")
        } finally {
            try { codec?.stop(); codec?.release() } catch (_: Exception) {}
            try { track?.stop(); track?.release() } catch (_: Exception) {}
        }
    }

    companion object {
        private const val RATE = 48_000
        private const val CHANNELS = 2
        private const val MAX_BACKLOG = 10
    }
}
