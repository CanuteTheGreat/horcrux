cargo test -p horcrux-api --lib svcvm > /tmp/occ-t.txt 2>&1; echo rc=$?
grep -E "^test |^test result|^error" /tmp/occ-t.txt | head -20
