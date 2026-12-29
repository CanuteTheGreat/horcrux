#!/usr/bin/env bash
# lane: privgate-entries
# why: PRIVILEGES.d holds one entry per file; a file that is not NAME.entry or holds no valid entry would be silently unread, so it is red here
python3 -I ci/test_privgate_entries.py
