//! The one place that starts programs. Tests use [`Fake`], the product uses [`Real`].
use crate::{err, Result};
use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Default)]
pub struct Out {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Out {
    pub fn ok(&self) -> bool {
        self.code == 0
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

pub trait Runner {
    /// Run `prog args` with `stdin` (if any) and the extra environment; a missing program is an error, a non-zero exit is not.
    fn run(
        &self,
        prog: &str,
        args: &[String],
        stdin: Option<&[u8]>,
        env: &[(String, String)],
    ) -> Result<Out>;
}

pub struct Real;

impl Runner for Real {
    fn run(
        &self,
        prog: &str,
        args: &[String],
        stdin: Option<&[u8]>,
        env: &[(String, String)],
    ) -> Result<Out> {
        let mut c = Command::new(prog);
        c.args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in env {
            c.env(k, v);
        }
        let mut child = c
            .spawn()
            .map_err(|e| crate::Error::Msg(format!("cannot start {prog}: {e}")))?;
        if let (Some(data), Some(mut si)) = (stdin, child.stdin.take()) {
            // a program that exits early closes the pipe: not an error here, its exit code tells
            let _ = si.write_all(data);
        }
        let o = child.wait_with_output()?;
        Ok(Out {
            code: o.status.code().unwrap_or(-1),
            stdout: o.stdout,
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        })
    }
}

/// Scripted runner for tests: answers by the first rule whose `prefix` matches "prog arg arg ..."; records every call (stdin as lossy text).
pub struct Fake {
    pub rules: std::sync::Mutex<Vec<(String, Out)>>,
    pub calls: std::sync::Mutex<Vec<(String, Option<Vec<u8>>)>>,
}

impl Fake {
    pub fn new() -> Self {
        Fake {
            rules: Default::default(),
            calls: Default::default(),
        }
    }
    pub fn on(&self, prefix: &str, code: i32, stdout: &str) -> &Self {
        self.rules.lock().unwrap().push((
            prefix.into(),
            Out {
                code,
                stdout: stdout.as_bytes().to_vec(),
                stderr: if code != 0 {
                    "fake failure".into()
                } else {
                    String::new()
                },
            },
        ));
        self
    }
    pub fn called(&self, prefix: &str) -> bool {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .any(|(c, _)| c.starts_with(prefix))
    }
    pub fn count(&self, prefix: &str) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(c, _)| c.starts_with(prefix))
            .count()
    }
    pub fn stdin_of(&self, prefix: &str) -> Option<Vec<u8>> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .find(|(c, _)| c.starts_with(prefix))
            .and_then(|(_, s)| s.clone())
    }
}

impl Default for Fake {
    fn default() -> Self {
        Self::new()
    }
}

impl Runner for Fake {
    fn run(
        &self,
        prog: &str,
        args: &[String],
        stdin: Option<&[u8]>,
        _env: &[(String, String)],
    ) -> Result<Out> {
        let line = std::iter::once(prog.to_string())
            .chain(args.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ");
        self.calls
            .lock()
            .unwrap()
            .push((line.clone(), stdin.map(|s| s.to_vec())));
        for (p, o) in self.rules.lock().unwrap().iter() {
            if line.starts_with(p.as_str()) {
                return Ok(o.clone());
            }
        }
        err(format!("fake runner: no rule for `{line}`"))
    }
}
