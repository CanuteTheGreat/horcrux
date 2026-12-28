#!/usr/bin/env bash
# lane: native-frame-core
# why: the frame and label the native viewers (desktop, Android, iOS) draw from the node's record, the palette equal to the node's, the
#      question queue, and the picture converter's refusal of wrong sizes: the parts of the native frame that need no window
cargo test -p horcrux-console-client --lib -- frame:: ask::
cargo test -p horcrux-media --lib -- yuv::
