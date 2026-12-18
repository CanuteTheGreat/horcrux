//! The Horcrux printer on Windows guests: Windows' own "Microsoft Print To
//! PDF" driver on a local port that is a file in `print_spool`, so every
//! job lands there as PDF without a Save dialog. The service (SYSTEM) adds
//! the printer and the spool (Users may modify it, the agent runs as the
//! signed-in user); the agent claims each finished job by renaming it
//! (the spooler holds the file open while it writes, so the rename fails
//! until the job is complete) and the file module sends it to the viewer.
use crate::config::Config;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The port file the printer writes every job to.
pub const PORT_FILE: &str = "job.pdf";

fn system32(exe: &str) -> PathBuf {
    let win = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    PathBuf::from(win).join("System32").join(exe)
}

/// PowerShell `-EncodedCommand` text (UTF-16LE, base64).
fn encoded(script: &str) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b: Vec<u8> = script
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    let mut s = String::with_capacity(b.len() * 4 / 3 + 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

/// The PowerShell that adds the spool, its ACL and the printer (idempotent).
pub fn setup_script(spool: &str, name: &str) -> String {
    let port = format!("{spool}\\{PORT_FILE}");
    format!(
        "$ErrorActionPreference='Stop'\n\
         $s='{spool}'; $p='{port}'; $n='{name}'\n\
         New-Item -ItemType Directory -Force -Path $s | Out-Null\n\
         function Wait-Spooler {{ $d = (Get-Date).AddSeconds(60); while ((Get-Date) -lt $d) {{ try {{ if ((Get-Service Spooler).Status -ne 'Running') {{ Start-Service Spooler }}; $null = Get-PrinterDriver -ErrorAction Stop; return }} catch {{ Start-Sleep -Seconds 2 }} }}; throw 'the print spooler does not answer' }}\n\
         function Restart-Spooler {{ Restart-Service Spooler -Force; Wait-Spooler }}\n\
         Wait-Spooler\n\
         if (-not (Get-PrinterDriver -Name 'Microsoft Print To PDF' -ErrorAction SilentlyContinue)) {{ try {{ Add-PrinterDriver -Name 'Microsoft Print To PDF' -ErrorAction Stop }} catch {{ Disable-WindowsOptionalFeature -Online -FeatureName 'Printing-PrintToPDFServices-Features' -NoRestart -ErrorAction SilentlyContinue | Out-Null; Enable-WindowsOptionalFeature -Online -FeatureName 'Printing-PrintToPDFServices-Features' -NoRestart -All | Out-Null; Restart-Spooler; Add-PrinterDriver -Name 'Microsoft Print To PDF' }} }}\n\
         Wait-Spooler\n\
         & icacls.exe $s /grant '*S-1-5-32-545:(OI)(CI)M' /Q | Out-Null\n\
         if (-not (Get-PrinterPort -Name $p -ErrorAction SilentlyContinue)) {{ Add-PrinterPort -Name $p }}\n\
         $q = Get-Printer -Name $n -ErrorAction SilentlyContinue\n\
         if (-not $q) {{ Add-Printer -Name $n -DriverName 'Microsoft Print To PDF' -PortName $p -Comment 'Prints to the Horcrux Console viewer' }}\n\
         elseif ($q.PortName -ne $p) {{ Set-Printer -Name $n -PortName $p }}\n"
    )
}

/// Run by the service at start: the printer and its spool.
pub fn ensure(cfg: &Config) -> Result<(), String> {
    if !cfg.print {
        return Ok(());
    }
    let out = Command::new(system32(r"WindowsPowerShell\v1.0\powershell.exe"))
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
        ])
        .arg(encoded(&setup_script(
            &cfg.print_spool,
            &cfg.print_printer_name,
        )))
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// The spool when the service has set it up.
pub fn spool(cfg: &Config) -> Option<PathBuf> {
    let p = PathBuf::from(&cfg.print_spool);
    (cfg.print && p.is_dir()).then_some(p)
}

/// Claim a finished job: rename the port file to a name of its own.
pub fn claim(dir: &Path) {
    let f = dir.join(PORT_FILE);
    if f.exists() {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let _ = std::fs::rename(&f, dir.join(format!("print-{ms}.pdf")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_command_is_utf16_base64() {
        // "ab" -> 61 00 62 00
        assert_eq!(encoded("ab"), "YQBiAA==");
        assert_eq!(encoded("a"), "YQA=");
        let s = setup_script(r"C:\ProgramData\Horcrux\print", "Horcrux");
        assert!(s.contains(r"C:\ProgramData\Horcrux\print\job.pdf"));
        assert!(s.contains("Microsoft Print To PDF"));
        assert!(s.contains("Printing-PrintToPDFServices-Features"));
        // a spooler that is down, or whose RPC answers an error after a failed driver add,
        // is restarted and waited for before the printer is created
        // an already enabled feature keeps its broken component until it is toggled once
        assert!(s.contains("Disable-WindowsOptionalFeature"));
        assert!(s.contains("function Wait-Spooler"));
        assert!(s.contains("Restart-Service Spooler -Force; Wait-Spooler"));
        assert!(s.matches("Wait-Spooler\n").count() >= 2);
    }
}
