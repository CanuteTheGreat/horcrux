# Runs in the Windows test image at build time (started by windows-test-image.py
# through the guest agent, detached): downloads the pinned cumulative updates
# from updates.json (sha256-checked), expands each .msu into C:\cu\<kb> and
# installs it with `dism /online /add-package` (the form that works on the
# 26100.1742 base; dism does not take the .msu itself). Writes
# C:\hxci-updates.done ("ok" or "fail: reason"); the whole DISM output goes to
# C:\hxci-updates.log. The image build reboots the guest afterwards.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$dir = 'C:\hxci-upd'
$cu = 'C:\cu'
$log = 'C:\hxci-updates.log'
function Say($m) { ('{0:u} {1}' -f (Get-Date), $m) | Add-Content -Path $log }
try {
    New-Item -ItemType Directory -Force -Path $dir, $cu | Out-Null
    $cfg = Get-Content -Raw -Path 'C:\hxci-updates.json' | ConvertFrom-Json
    foreach ($u in $cfg.updates) {
        $f = Join-Path $dir $u.file
        $ok = $false
        for ($i = 1; $i -le 5 -and -not $ok; $i++) {
            try {
                Say "download $($u.kb) (try $i)"
                Invoke-WebRequest -Uri $u.url -OutFile $f -UseBasicParsing
                $h = (Get-FileHash -Algorithm SHA256 -Path $f).Hash.ToLower()
                if ($h -eq $u.sha256) { $ok = $true } else { Say "sha256 mismatch for $($u.kb): $h"; Remove-Item -Force $f }
            } catch { Say "download failed: $_"; Start-Sleep -Seconds (10 * $i) }
        }
        if (-not $ok) { throw "could not download $($u.kb) with the pinned sha256" }
        $x = Join-Path $cu $u.kb
        Remove-Item -Recurse -Force $x -ErrorAction SilentlyContinue
        New-Item -ItemType Directory -Force -Path $x | Out-Null
        Say "expand $($u.kb)"
        $e = & expand.exe -F:* $f $x 2>&1 | Out-String
        if ($LASTEXITCODE -ne 0) { throw "expand $($u.kb) failed: $e" }
        Remove-Item -Force $f
        $dl = Join-Path $cu "dism-$($u.kb).log"
        Say "dism add-package $($u.kb)"
        cmd.exe /c "dism /online /add-package /packagepath:$x /norestart > $dl 2>&1"
        $code = $LASTEXITCODE
        $txt = Get-Content -Raw -Path $dl
        Say "dism $($u.kb) exit code $code`n$txt"
        # 0 = done, 3010 = done, reboot required
        if (($code -ne 0 -and $code -ne 3010) -or $txt -notmatch 'The operation completed successfully') {
            throw "dism $($u.kb) failed (exit code $code)"
        }
    }
    Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
    Set-Content -Path 'C:\hxci-updates.done' -Value 'ok'
} catch {
    Say "FAILED: $_"
    Set-Content -Path 'C:\hxci-updates.done' -Value "fail: $_"
}
