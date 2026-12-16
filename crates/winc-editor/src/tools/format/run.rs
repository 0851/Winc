//! 运行格式化工具，处理普通文档和大文件的输出及错误。

use super::*;

impl Formatter {
    /// 运行格式化工具，检查并整理输出，算出逐行的修改。
    ///
    /// 会阻塞到工具结束、超时或被取消，应在后台线程调用。
    ///
    /// # Errors
    ///
    /// 找不到程序、工具出错退出、超时、取消，或输出无法使用时返回 [`FormatError`]。
    pub fn run(&self, job: Job, cancel: &Cancel) -> Result<Formatted, FormatError> {
        let plan = &self.resolve(&job.plan)?;
        let tool = plan.tool().into_owned();
        let range_args = match &plan.range {
            Some(range) if !plan.fragment => {
                plan.range_args()?.iter().map(|a| range.expand(a)).collect()
            }
            _ => Vec::new(),
        };
        let program = self.locate_program(plan, &tool)?;

        // 发行版内的工具只接受发行版内的路径，远端主机上的工具只接受那台主机上的路径。
        let remote = winc_backend::is_remote(&plan.file);
        let place = crate::wsl::locate_here(&plan.file);
        let file = match &place {
            Some(place) => PathBuf::from(&place.path),
            None if remote => PathBuf::from(winc_backend::native_lossy(&plan.file).into_owned()),
            None => plan.file.clone(),
        };
        // 工具收到的内容统一为 LF，使只用 CR 换行的旧文件不会被当作一整行；输出再转换回文件
        // 原有的换行符。`old` 留着和输出比较；送去格式化的输入直接移交给写标准输入的线程。
        let old = job.text.to_string();
        let unified = unify_newlines(&old, "\n");
        let range = plan.range.as_ref().filter(|_| plan.fragment);
        let fragment = range.map(|range| Fragment::cut(&unified, range));
        // 只交出所选内容时留着全文，输出放回原处时要用。
        let (input, whole) = match &fragment {
            Some(fragment) => (fragment.sent.clone(), Some(unified)),
            None => (unified.into_owned(), None),
        };

        // 用临时文件的命令把内容交给文件而不是标准输入，结果也从文件读回；只有本机的文件能这样
        // 处理。
        let temp = if uses_temp_file(&plan.args) {
            if remote || place.is_some() {
                let message = t!("format-temp-file-local-only", tool = tool.as_str());
                return Err(FormatError::Failed(message));
            }
            let created = temp::TempFile::create(&plan.file, &input);
            Some(created.map_err(|e| temp_file_failed(&e))?)
        } else {
            None
        };
        // 读磁盘文件的命令可能直接改写那个文件，并只在标准输出里打印提示。运行前记下文件内容，
        // 运行后比较。
        let on_disk = (passes_file(&plan.args) && !remote && place.is_none())
            .then(|| winc_backend::fs::read(&plan.file).ok())
            .flatten();
        let (mut command, args) = self.build_command(
            plan,
            &program,
            &file,
            temp.as_ref().map(temp::TempFile::path),
            &range_args,
            place.as_ref(),
        );

        let input = if temp.is_some() {
            Vec::new()
        } else {
            input.into_bytes()
        };
        let output = process::run(&mut command, input, job.timeout, cancel)
            .map_err(|e| map_run_error(e, &tool, job.timeout))?;

        if on_disk.is_some_and(|before| winc_backend::fs::read(&plan.file).ok() != Some(before)) {
            return Err(FormatError::Failed(t!(
                "format-tool-edited-file",
                tool = tool.as_str()
            )));
        }

        let stderr = String::from_utf8_lossy(&output.stderr);
        let name = display_name(&plan.file);
        let transcript = || build_transcript(&tool, &args, &name, output.status, &stderr);
        // ESLint 不直接输出修复后的内容，见 `eslint_output`。仍有无法自动修复的问题时退出码是 1，
        // 不算失败。按参数 `--fix-dry-run` 识别，而不是按程序名：项目里的路径是
        // `node_modules/.bin/eslint`，Windows 上是 `eslint.cmd`，用户也可能在外面套一层 `npx`。
        let eslint = plan.args.iter().any(|a| a == ESLINT_DRY_RUN);
        let finished = output.status.success() || (eslint && output.status.code() == Some(1));
        if !finished {
            return Err(tool_failed(
                &tool,
                &name,
                output.status,
                &stderr,
                transcript(),
            ));
        }
        // 用临时文件的命令在标准输出里只打印处理情况，结果在临时文件里。
        let stdout = match &temp {
            Some(temp) => temp.read().map_err(|e| temp_file_failed(&e))?,
            None => output.stdout,
        };
        if stdout.is_empty() && !old.is_empty() {
            let message = t!("format-no-output", tool = tool.as_str());
            return Err(if stderr.trim().is_empty() {
                FormatError::Failed(message)
            } else {
                FormatError::Tool {
                    message,
                    output: transcript(),
                }
            });
        }
        let Ok(formatted) = String::from_utf8(stdout) else {
            let message = t!("format-output-not-utf8", tool = tool.as_str());
            return Err(FormatError::Failed(message));
        };

        let formatted = if eslint {
            eslint_output(&formatted, &unify_newlines(&old, "\n"), &tool)?
        } else {
            formatted
        };
        let formatted = formatted.strip_prefix('\u{feff}').unwrap_or(&formatted);
        let joined =
            (fragment.zip(whole)).map(|(fragment, whole)| fragment.join(&whole, formatted));
        let formatted = joined.as_deref().unwrap_or(formatted);
        let new = unify_newlines(formatted, job.line_ending.as_str());
        let changes = diff::line_changes(&old, &new);
        let lines = changes
            .iter()
            .map(|c| line_count(&c.removed).max(line_count(&c.inserted)))
            .sum();
        Ok(Formatted {
            changes,
            lines,
            tool,
        })
    }

    /// 以流式 I/O 运行外部格式化工具处理大文件（> 16 MiB），不把全文载入内存，也不受 64 MiB
    /// `MAX_OUTPUT` 缓冲上限约束。
    ///
    /// 原文通过 [`LargeText::write_to`] 边读边写进子进程标准输入（或同目录临时文件），子进程
    /// 标准输出边校验 UTF-8、去 BOM、统一换行符，边落盘到缓存目录匿名临时文件，结束后并行
    /// 建索引为新的 [`LargeText`]。
    ///
    /// # Errors
    ///
    /// 远端大文件、ESLint 报告模式、找不到程序、工具出错/超时/取消或输出不是合法 UTF-8 时
    /// 返回 [`FormatError`]。
    pub fn run_large(
        &self,
        job: LargeJob,
        cancel: &Cancel,
    ) -> Result<Option<LargeFormatted>, FormatError> {
        use std::io::{Read, Write};

        let plan = &self.resolve(&job.plan)?;
        let tool = plan.tool().into_owned();
        if plan.args.iter().any(|a| a == ESLINT_DRY_RUN) {
            return Err(FormatError::Unavailable(
                t!("format-file-too-large").to_owned(),
            ));
        }
        let remote = winc_backend::is_remote(&plan.file);
        if remote {
            return Err(FormatError::Unavailable(
                t!("format-file-too-large").to_owned(),
            ));
        }

        let program = self.locate_program(plan, &tool)?;

        let place = crate::wsl::locate_here(&plan.file);
        let file = match &place {
            Some(place) => PathBuf::from(&place.path),
            None => plan.file.clone(),
        };
        let temp = if uses_temp_file(&plan.args) {
            if place.is_some() {
                let message = t!("format-temp-file-local-only", tool = tool.as_str());
                return Err(FormatError::Failed(message));
            }
            let created = temp::TempFile::create_with(&plan.file, |f| {
                let mut writer = std::io::BufWriter::with_capacity(128 << 10, f);
                job.text.write_to(&mut writer)?;
                writer.flush()
            });
            Some(created.map_err(|e| temp_file_failed(&e))?)
        } else {
            None
        };

        let (mut command, args) = self.build_command(
            plan,
            &program,
            &file,
            temp.as_ref().map(temp::TempFile::path),
            &[],
            place.as_ref(),
        );

        let stdin_writer: Option<process::StdinWriter> = if temp.is_some() {
            None
        } else {
            let input_text = job
                .text
                .try_clone()
                .map_err(|e| FormatError::Failed(e.to_string()))?;
            Some(Box::new(move |stdin| {
                let mut writer = std::io::BufWriter::with_capacity(128 << 10, stdin);
                let _ = input_text.write_to(&mut writer);
                let _ = writer.flush();
            }))
        };

        let max_output = job.text.total_bytes().saturating_mul(4).max(256 << 20);
        let scratch =
            LargeText::open_formatted_scratch().map_err(|e| FormatError::Failed(e.to_string()))?;
        let norm = Arc::new(Mutex::new(Some(NormalizeWriter::new(
            scratch,
            job.line_ending,
            max_output,
        ))));
        let sink_norm = Arc::clone(&norm);
        let use_temp = temp.is_some();
        let stdout_sink: process::StdoutSink = if use_temp {
            Box::new(|_| Ok(()))
        } else {
            Box::new(move |chunk| {
                let mut guard = sink_norm.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(writer) = guard.as_mut() {
                    writer.push(chunk)?;
                }
                Ok(())
            })
        };

        let (status, stderr_bytes) =
            process::run_streaming(&mut command, stdin_writer, stdout_sink, job.timeout, cancel)
                .map_err(|e| match e {
                    RunError::TooLarge => FormatError::Failed(t!(
                        "format-output-too-large",
                        tool = tool.as_str(),
                        size = max_output >> 20
                    )),
                    other => map_run_error(other, &tool, job.timeout),
                })?;

        let stderr = String::from_utf8_lossy(&stderr_bytes);
        let name = display_name(&plan.file);
        let transcript = || build_transcript(&tool, &args, &name, status, &stderr);

        if !status.success() {
            return Err(tool_failed(&tool, &name, status, &stderr, transcript()));
        }

        let mut writer = norm
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .ok_or_else(|| FormatError::Failed(t!("format-no-output", tool = tool.as_str())))?;

        if let Some(temp) = &temp {
            let mut reader = temp.open().map_err(|e| temp_file_failed(&e))?;
            let mut buf = vec![0u8; 128 << 10];
            loop {
                let n = reader.read(&mut buf).map_err(|e| temp_file_failed(&e))?;
                if n == 0 {
                    break;
                }
                writer.push(&buf[..n]).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::FileTooLarge {
                        FormatError::Failed(t!(
                            "format-output-too-large",
                            tool = tool.as_str(),
                            size = max_output >> 20
                        ))
                    } else {
                        FormatError::Failed(e.to_string())
                    }
                })?;
            }
        }

        let (out, bytes, lines, not_utf8) = writer
            .finish()
            .map_err(|e| FormatError::Failed(e.to_string()))?;

        if not_utf8 {
            return Err(FormatError::Failed(t!(
                "format-output-not-utf8",
                tool = tool.as_str()
            )));
        }
        if bytes == 0 {
            let message = t!("format-no-output", tool = tool.as_str());
            return Err(if stderr.trim().is_empty() {
                FormatError::Failed(message)
            } else {
                FormatError::Tool {
                    message,
                    output: transcript(),
                }
            });
        }
        if job.text.original_changed() {
            return Err(FormatError::Failed(
                t!("editor-original-changed").to_owned(),
            ));
        }

        let mut out = out;
        if bytes == job.text.total_bytes() {
            out.flush()
                .map_err(|e| FormatError::Failed(e.to_string()))?;
            let mut file = out
                .into_inner()
                .map_err(|e| FormatError::Failed(e.into_error().to_string()))?;
            if job
                .text
                .equals_file(&mut file)
                .map_err(|e| FormatError::Failed(e.to_string()))?
            {
                return Ok(None);
            }
            out = std::io::BufWriter::with_capacity(128 << 10, file);
        }

        let formatted = job
            .text
            .finish_formatted(out)
            .map_err(|e| FormatError::Failed(e.to_string()))?;
        Ok(Some(LargeFormatted {
            text: formatted,
            lines,
            tool,
        }))
    }
}

/// 把底层进程运行错误转换为面向用户的 [`FormatError`]。
fn map_run_error(err: RunError, tool: &str, timeout: Duration) -> FormatError {
    match err {
        RunError::Spawn(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let message = t!("format-tool-not-found", tool = tool);
            FormatError::missing(message, tool)
        }
        RunError::Spawn(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            FormatError::Failed(t!("format-no-permission", tool = tool))
        }
        RunError::Spawn(e) => {
            let error = e.to_string();
            FormatError::Failed(t!("format-spawn-failed", tool = tool, error = error))
        }
        RunError::Timeout => {
            let count = timeout.as_secs_f32().round() as u64;
            FormatError::Failed(t!("format-timeout", tool = tool, count = count))
        }
        RunError::TooLarge => {
            let size = MAX_OUTPUT >> 20;
            FormatError::Failed(t!("format-output-too-large", tool = tool, size = size))
        }
        RunError::Cancelled => FormatError::Cancelled,
    }
}

/// 构造外部工具非零退出时的 [`FormatError::Tool`] 并输出标准错误到日志。
fn tool_failed(
    tool: &str,
    name: &str,
    status: std::process::ExitStatus,
    stderr: &str,
    output: String,
) -> FormatError {
    for line in stderr.lines() {
        eprintln!("winc: {tool}: {line}");
    }
    let message = summary(stderr, tool, name).unwrap_or_else(|| match status.code() {
        Some(code) => t!("format-tool-error", tool = tool, code = code),
        None => t!("format-tool-exited", tool = tool),
    });
    FormatError::Tool { message, output }
}

/// 拼装外部工具的完整错误记录，供「查看输出」面板展示。
fn build_transcript(
    tool: &str,
    args: &[OsString],
    name: &str,
    status: std::process::ExitStatus,
    stderr: &str,
) -> String {
    let status = match status.code() {
        Some(code) => t!("format-exit-code", code = code),
        None => t!("format-killed-by-signal").to_owned(),
    };
    let command = std::iter::once(Cow::Borrowed(tool))
        .chain(args.iter().map(|a| a.to_string_lossy()))
        .map(|a| {
            if a.contains(' ') {
                format!("'{a}'").into()
            } else {
                a
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let note = t!("format-transcript-note", status = status);
    format!("$ {command} < {name}\n{note}\n\n{stderr}")
}
