#!/bin/sh
# Guest side of the console e2e's audio check (copied onto the boot CD
# next to the alsa-utils packages). No argument: sound driver, packages,
# mixer, prints HXAUDIO_READY. `tone`: a 440 Hz tone for about 6 s.
d=$(dirname "$0")
if [ "$1" = tone ]; then
  speaker-test -D plughw:0,0 -c 2 -r 48000 -t sine -f 440 -l 3 >/dev/null 2>&1
  echo "HXAUDIO_PLAYED rc=$?"
  exit 0
fi
if [ "$1" = record ]; then
  arecord -q -D plughw:0,0 -c 1 -r 16000 -f S16_LE -t raw -d 2 /tmp/hxmic.pcm || exit 1
  # fixed-width hex lines: a damaged serial line costs only that line
  { echo HXMIC_BEGIN; od -An -v -tx1 -w32 /tmp/hxmic.pcm || hexdump -v -e '32/1 "%02x" "\n"' /tmp/hxmic.pcm; echo HXMIC_END; } > /dev/ttyS0
  exit 0
fi
modprobe snd-hda-intel
apk add -q --allow-untrusted --force-non-repository --no-network "$d"/*.apk
for i in 1 2 3 4 5; do [ -e /dev/snd/pcmC0D0p ] && break; sleep 1; done
for c in Master PCM Front; do amixer -q -c 0 sset "$c" 100% unmute 2>/dev/null; done
amixer -q -c 0 sset Capture 100% cap 2>/dev/null
ls /dev/snd
echo HXAUDIO_READY
