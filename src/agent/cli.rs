// SPDX-License-Identifier: GPL-3.0-only

use std::io::{self, Write};
use std::str::FromStr;

use serde_json::{Value, json};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE};

use super::{AgentError, AgentResult, CaptureRequest, CaptureTarget, ErrorCode, OcrFormat, Rect, Request, UiTarget};

enum Command {
    Request(Request),
    Mcp,
}

/// Arguments exclude the executable name. An empty argument list starts the tray application.
pub fn dispatch(args: &[String]) -> Option<i32> {
    let first = args.first()?;
    if first == "--pin-file" || first.starts_with("--pin-file=") {
        return None;
    }
    attach_parent_console();
    Some(match parse_command(first, &args[1..]) {
        Ok(Command::Mcp) => match super::mcp::serve() {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("[loupe] MCP stdio: {error}");
                1
            }
        },
        Ok(Command::Request(request)) => write_cli_result(super::execute(request)),
        Err(error) => write_cli_result(Err(error)),
    })
}

fn attach_parent_console() {
    // Preserve a valid inherited stdout (for example a pipe owned by an MCP host).
    unsafe {
        if GetStdHandle(STD_OUTPUT_HANDLE).map_or(true, |handle| handle.is_invalid()) {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn write_cli_result(result: AgentResult) -> i32 {
    let (value, code) = cli_result(result);
    let mut stdout = io::stdout().lock();
    if let Err(error) = write_line(&mut stdout, &value) {
        eprintln!("[loupe] stdout: {error}");
        return 1;
    }
    code
}

pub(super) fn cli_result(result: AgentResult) -> (Value, i32) {
    match result {
        Ok(mut value) => {
            value["ok"] = Value::Bool(true);
            (value, 0)
        }
        Err(error) => (json!({"ok": false, "error": error}), 1),
    }
}

pub(super) fn write_line(output: &mut impl Write, message: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *output, message)?;
    output.write_all(b"\n")?;
    output.flush()
}

fn parse_command(name: &str, args: &[String]) -> Result<Command, AgentError> {
    let mut args = args.iter().map(String::as_str).peekable();
    let request = match name {
        "capture" => Request::Capture(parse_capture(&mut args)?),
        "ocr" => parse_ocr(&mut args)?,
        "windows" => Request::Windows,
        "ui-tree" => parse_ui_tree(&mut args)?,
        "select" => Request::Select {
            ocr: args.next_if_eq(&"--ocr").is_some(),
        },
        "pin" => parse_pin(&mut args)?,
        "steps" if args.next() == Some("start") && args.next() == Some("--wait") => Request::RecordSteps,
        "steps" => return Err(argument_error("用法：loupe steps start --wait")),
        "doctor" => Request::Doctor,
        "history" => parse_history(&mut args)?,
        "point" => parse_point(&mut args)?,
        "mcp" if args.peek().is_none() => return Ok(Command::Mcp),
        _ => return Err(argument_error(format!("未知命令：{name}"))),
    };
    if let Some(unexpected) = args.next() {
        return Err(argument_error(format!("多余的参数：{unexpected}")));
    }
    Ok(Command::Request(request))
}

fn parse_capture<'a>(args: &mut impl Iterator<Item = &'a str>) -> Result<CaptureRequest, AgentError> {
    let mut out = None;
    let mut ocr = false;
    let mut redact = false;
    let mut max_side = None;
    let mut target = None;
    while let Some(flag) = args.next() {
        let source = match flag {
            "--monitor" => CaptureTarget::Monitor(number(next_value(args, flag)?, flag)?),
            "--window" => CaptureTarget::Window(next_value(args, flag)?.into()),
            "--region" => CaptureTarget::Region(region(next_value(args, flag)?, flag)?),
            "--active" => CaptureTarget::Active,
            "--out" => {
                out = Some(next_value(args, flag)?.into());
                continue;
            }
            "--ocr" => {
                ocr = true;
                continue;
            }
            "--redact" => {
                redact = true;
                continue;
            }
            "--max-side" => {
                max_side = Some(positive(next_value(args, flag)?, flag)?);
                continue;
            }
            _ => return Err(argument_error(format!("未知截图参数：{flag}"))),
        };
        if target.replace(source).is_some() {
            return Err(argument_error("只可指定一种截图范围"));
        }
    }
    Ok(CaptureRequest {
        target: target.unwrap_or(CaptureTarget::Monitor(0)),
        out,
        ocr,
        redact,
        max_side,
    })
}

fn parse_ocr<'a>(args: &mut impl Iterator<Item = &'a str>) -> Result<Request, AgentError> {
    let path = next_value(args, "ocr")?.into();
    let format = match args.next() {
        None => OcrFormat::Text,
        Some("--format") => match next_value(args, "--format")? {
            "text" => OcrFormat::Text,
            "markdown" => OcrFormat::Markdown,
            "json" => OcrFormat::Json,
            _ => return Err(argument_error("--format 需要 text、markdown 或 json")),
        },
        Some(flag) => return Err(argument_error(format!("未知 OCR 参数：{flag}"))),
    };
    Ok(Request::Ocr { path, format })
}

fn parse_ui_tree<'a>(args: &mut impl Iterator<Item = &'a str>) -> Result<Request, AgentError> {
    let mut target = None;
    let mut depth = 6;
    while let Some(flag) = args.next() {
        let item = match flag {
            "--window" => UiTarget::Window(next_value(args, flag)?.into()),
            "--point" => {
                let (x, y) = point(next_value(args, flag)?, flag)?;
                UiTarget::Point(x, y)
            }
            "--depth" => {
                depth = number(next_value(args, flag)?, flag)?;
                continue;
            }
            _ => return Err(argument_error(format!("未知控件树参数：{flag}"))),
        };
        if target.replace(item).is_some() {
            return Err(argument_error("只可指定一个控件树起点"));
        }
    }
    let target = target.ok_or_else(|| argument_error("ui-tree 需要 --window 或 --point"))?;
    Ok(Request::UiTree { target, depth })
}

fn parse_pin<'a>(args: &mut impl Iterator<Item = &'a str>) -> Result<Request, AgentError> {
    let path = next_value(args, "pin")?.into();
    let at = match args.next() {
        None => None,
        Some("--at") => Some(point(next_value(args, "--at")?, "--at")?),
        Some(flag) => return Err(argument_error(format!("未知贴图参数：{flag}"))),
    };
    Ok(Request::Pin { path, at })
}

fn parse_history<'a>(args: &mut impl Iterator<Item = &'a str>) -> Result<Request, AgentError> {
    let mut words = Vec::new();
    let mut limit = super::history::DEFAULT_LIMIT;
    while let Some(arg) = args.next() {
        match arg {
            "--limit" => limit = positive(next_value(args, arg)?, arg)?,
            flag if flag.starts_with("--") => return Err(argument_error(format!("未知历史参数：{flag}"))),
            word => words.push(word),
        }
    }
    Ok(Request::History {
        query: words.join(" "),
        limit,
    })
}

fn parse_point<'a>(args: &mut impl Iterator<Item = &'a str>) -> Result<Request, AgentError> {
    let (mut rect, mut label, mut seconds) = (None, None, None);
    while let Some(flag) = args.next() {
        match flag {
            "--rect" => rect = Some(region(next_value(args, flag)?, flag)?),
            "--label" => label = Some(next_value(args, flag)?.to_owned()),
            "--seconds" => seconds = Some(positive(next_value(args, flag)?, flag)?),
            _ => return Err(argument_error(format!("未知指示参数：{flag}"))),
        }
    }
    let rect = rect.ok_or_else(|| argument_error("point 需要 --rect x,y,宽,高"))?;
    super::point_request(rect, label, seconds)
}

fn next_value<'a>(args: &mut impl Iterator<Item = &'a str>, flag: &str) -> Result<&'a str, AgentError> {
    args.next()
        .filter(|value| !value.trim().is_empty() && !value.starts_with("--"))
        .ok_or_else(|| argument_error(format!("{flag} 缺少值")))
}

fn number<T: FromStr>(value: &str, flag: &str) -> Result<T, AgentError> {
    value
        .trim()
        .parse()
        .map_err(|_| argument_error(format!("{flag} 的数值无效：{value}")))
}

fn positive(value: &str, flag: &str) -> Result<u32, AgentError> {
    let value = number(value, flag)?;
    if value == 0 {
        return Err(argument_error(format!("{flag} 需要正整数")));
    }
    Ok(value)
}

fn coordinates<'a, const N: usize>(value: &'a str, flag: &str) -> Result<[&'a str; N], AgentError> {
    value
        .split(',')
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| argument_error(format!("{flag} 需要 {N} 个逗号分隔的值")))
}

fn point(value: &str, flag: &str) -> Result<(i32, i32), AgentError> {
    let [x, y] = coordinates(value, flag)?;
    Ok((number(x, flag)?, number(y, flag)?))
}

fn region(value: &str, flag: &str) -> Result<Rect, AgentError> {
    let [x, y, w, h] = coordinates(value, flag)?;
    Ok(Rect {
        x: number(x, flag)?,
        y: number(y, flag)?,
        w: positive(w, flag)?,
        h: positive(h, flag)?,
    })
}

fn argument_error(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::InvalidArgument, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Command, AgentError> {
        let owned = args[1..].iter().map(|arg| (*arg).into()).collect::<Vec<_>>();
        parse_command(args[0], &owned)
    }

    fn request(args: &[&str]) -> Request {
        let Command::Request(request) = parse(args).expect("valid command") else {
            panic!("expected request")
        };
        request
    }

    #[test]
    fn parses_capture_target_and_output_options() {
        let expected = Request::Capture(CaptureRequest {
            target: CaptureTarget::Region(Rect {
                x: -600,
                y: 10,
                w: 300,
                h: 200,
            }),
            out: Some(r"C:\截图目录\a b.png".into()),
            ocr: true,
            redact: true,
            max_side: Some(1920),
        });
        assert_eq!(
            request(&[
                "capture",
                "--region",
                "-600, 10,300,200",
                "--ocr",
                "--max-side",
                "1920",
                "--redact",
                "--out",
                r"C:\截图目录\a b.png"
            ]),
            expected
        );
        for (args, target) in [
            (&[][..], CaptureTarget::Monitor(0)),
            (&["--monitor", "2"][..], CaptureTarget::Monitor(2)),
            (&["--window", "0x123abc"][..], CaptureTarget::Window("0x123abc".into())),
            (&["--active"][..], CaptureTarget::Active),
        ] {
            let mut full_args = vec!["capture"];
            full_args.extend_from_slice(args);
            assert_eq!(
                request(&full_args),
                Request::Capture(CaptureRequest {
                    target,
                    out: None,
                    ocr: false,
                    redact: false,
                    max_side: None,
                })
            );
        }
    }

    #[test]
    fn parses_ocr_tree_select_pin_and_info_requests() {
        assert_eq!(
            request(&["ocr", "a.png"]),
            Request::Ocr {
                path: "a.png".into(),
                format: OcrFormat::Text
            }
        );
        assert_eq!(
            request(&["ocr", "a.png", "--format", "markdown"]),
            Request::Ocr {
                path: "a.png".into(),
                format: OcrFormat::Markdown
            }
        );
        assert_eq!(
            request(&["ocr", "a.png", "--format", "json"]),
            Request::Ocr {
                path: "a.png".into(),
                format: OcrFormat::Json
            }
        );
        assert_eq!(
            request(&["ui-tree", "--point", "10,-20", "--depth", "3"]),
            Request::UiTree {
                target: UiTarget::Point(10, -20),
                depth: 3
            }
        );
        assert_eq!(
            request(&["ui-tree", "--window", "记事本"]),
            Request::UiTree {
                target: UiTarget::Window("记事本".into()),
                depth: 6
            }
        );
        assert_eq!(request(&["select"]), Request::Select { ocr: false });
        assert_eq!(request(&["select", "--ocr"]), Request::Select { ocr: true });
        assert_eq!(
            request(&["pin", "demo.png", "--at", "-10,-20"]),
            Request::Pin {
                path: "demo.png".into(),
                at: Some((-10, -20))
            }
        );
        assert_eq!(request(&["windows"]), Request::Windows);
        assert_eq!(request(&["doctor"]), Request::Doctor);
        assert_eq!(request(&["steps", "start", "--wait"]), Request::RecordSteps);
        assert!(matches!(parse(&["mcp"]), Ok(Command::Mcp)));
    }

    #[test]
    fn parses_history_and_point_requests() {
        assert_eq!(
            request(&["history", "报错", "4207", "--limit", "3"]),
            Request::History {
                query: "报错 4207".into(),
                limit: 3
            }
        );
        assert_eq!(
            request(&["history"]),
            Request::History {
                query: String::new(),
                limit: 10
            }
        );
        assert_eq!(
            request(&[
                "point",
                "--rect",
                "-10,20,300,40",
                "--label",
                " 点这个
按钮 "
            ]),
            Request::Point {
                rect: Rect {
                    x: -10,
                    y: 20,
                    w: 300,
                    h: 40
                },
                label: Some("点这个 按钮".into()),
                seconds: 6
            }
        );
        for bad in [
            &["point"][..],
            &["point", "--rect", "0,0,0,5"],
            &["point", "--rect", "0,0,5,5", "--seconds", "61"],
            &["history", "--since", "1"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?} 应被拒绝");
        }
    }

    #[test]
    fn rejects_invalid_cli_options() {
        for args in [
            &["capture", "--monitor", "0", "--active"][..],
            &["capture", "--region", "0,0,0,1"][..],
            &["capture", "--out", "--ocr"][..],
            &["capture", "--max-side", "0"][..],
            &["ocr", "a.png", "--format", "html"][..],
            &["ui-tree", "--depth", "6"][..],
            &["ui-tree", "--point", "1,2", "--window", "memo"][..],
            &["select", "--unknown"][..],
            &["pin", "a.png", "--at", "1,2,3"][..],
            &["windows", "extra"][..],
            &["doctor", "extra"][..],
            &["steps", "start"][..],
            &["steps", "start", "--wait", "extra"][..],
            &["mcp", "extra"][..],
        ] {
            assert!(
                matches!(
                    parse(args),
                    Err(AgentError {
                        code: ErrorCode::InvalidArgument,
                        ..
                    })
                ),
                "{args:?}"
            );
        }
        assert_eq!(dispatch(&[]), None);
        assert_eq!(dispatch(&["--pin-file=x.png".into()]), None);
        assert_eq!(dispatch(&["--pin-file".into(), "x.png".into()]), None);
    }

    #[test]
    fn json_envelopes_preserve_command_result_fields_and_use_one_line() {
        for data in [
            json!({"path":"shot.png", "width":320, "height":180}),
            json!({"text":"你好\n下一行"}),
            json!({"windows":[]}),
            json!({"nodes":[], "truncated":false}),
            json!({"path":"picked.png"}),
            json!({"handle":"0x10"}),
            json!({"version":"0.14.1"}),
        ] {
            let (message, exit_code) = cli_result(Ok(data.clone()));
            let mut expected = data;
            expected["ok"] = json!(true);
            assert_eq!((message.clone(), exit_code), (expected, 0));
            let mut bytes = Vec::new();
            write_line(&mut bytes, &message).unwrap();
            assert_eq!(bytes.iter().filter(|&&byte| byte == b'\n').count(), 1);
            assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), message);
        }
        assert_eq!(
            cli_result(Err(AgentError::new(ErrorCode::Cancelled, "框选已取消"))),
            (
                json!({"ok":false, "error":{"code":"cancelled", "message":"框选已取消"}}),
                1
            )
        );
    }
}
