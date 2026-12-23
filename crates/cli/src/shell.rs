//! The shell owns line editing and in-memory history only. Each line is an ordinary invocation.
use super::{
    args::{Cli, Group},
    execution, home_flow, locale, output, overview, preferences, terminal,
};
use rustyline::{
    CompletionType, Config, Editor, Helper,
    completion::{Completer, Pair},
    error::ReadlineError,
    highlight::Highlighter,
    hint::Hinter,
    history::DefaultHistory,
    validate::Validator,
};
use std::{
    cell::RefCell,
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

#[cfg(not(target_os = "windows"))]
use shell_words::split;
#[cfg(target_os = "windows")]
fn split(line: &str) -> anyhow::Result<Vec<String>> {
    // CommandLineToArgvW treats the executable specially. Prefix a synthetic
    // argv[0] so paths, quotes, and backslashes follow native argument rules.
    Ok(super::host::windows_arguments(&format!("ly {line}"))?
        .into_iter()
        .skip(1)
        .collect())
}

struct Completion(RefCell<clap::Command>);
impl Helper for Completion {}
impl Validator for Completion {}
impl Highlighter for Completion {}
impl Hinter for Completion {
    type Hint = String;
}
impl Completer for Completion {
    type Candidate = Pair;
    fn complete(&self, line: &str, pos: usize, _: &rustyline::Context<'_>) -> rustyline::Result<(usize, Vec<Pair>)> {
        let before = &line[..pos];
        let start = before.trim_end_matches(|c: char| !c.is_whitespace()).len();
        let Ok(mut words) = split(&before[..start]) else {
            return Ok((pos, vec![]));
        };
        if words.first().is_some_and(|word| word == "commands") {
            words.remove(0);
        }
        let mut args = argv(words);
        let index = args.len();
        args.push(before[start..].into());
        let matches = clap_complete::engine::complete(&mut self.0.borrow_mut(), args, index, None)?
            .into_iter()
            .filter(|v| !v.is_hide_set())
            .map(|v| {
                let value = v.get_value().to_string_lossy().into_owned();
                Pair {
                    display: value.clone(),
                    replacement: value,
                }
            })
            .collect();
        Ok((start, matches))
    }
}

fn argv(words: Vec<String>) -> Vec<OsString> {
    std::iter::once(OsString::from("ly"))
        .chain(words.into_iter().map(OsString::from))
        .collect()
}

fn menu(ctx: &output::Context) -> io::Result<()> {
    let actions = if crate::LOCAL_PREVIEW {
        ctx.locale.text(
            "1 Play   2 Add library   3 Create region   0 Exit",
            "1 播放音乐   2 添加曲库   3 创建区域   0 退出",
        )
    } else {
        ctx.locale.text(
            "1 Play   2 Add library   3 Connect device   4 Create region   0 Exit",
            "1 播放音乐   2 添加曲库   3 连接设备   4 创建区域   0 退出",
        )
    };
    writeln!(
        io::stdout(),
        "{actions}\n{}",
        ctx.locale.text(
            "Enter a command or number. Tab completes, help lists commands, Ctrl-D leaves the host running.",
            "输入命令或序号，Tab 补全，help 查看命令，Ctrl-D 退出会话并保留宿主。"
        )
    )
}

pub(super) async fn run(mut ctx: output::Context, no_wait: bool) -> ExitCode {
    match session(&mut ctx, no_wait).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => terminal::failure(error, false, &ctx),
    }
}

async fn session(ctx: &mut output::Context, no_wait: bool) -> anyhow::Result<()> {
    let mut editor = Editor::<Completion, DefaultHistory>::with_config(
        Config::builder()
            .completion_type(CompletionType::List)
            .history_ignore_space(true)
            .build(),
    )?;
    editor.set_helper(Some(Completion(RefCell::new(locale::command(ctx.locale)))));
    overview::run(ctx, false).await;
    menu(ctx)?;
    loop {
        let line = match editor.readline("ly> ") {
            Ok(line) => line,
            Err(ReadlineError::Interrupted) => continue,
            Err(ReadlineError::Eof) => break,
            Err(error) => return Err(error.into()),
        };
        match line.trim() {
            "0" | "exit" | "quit" => break,
            "" | "menu" => {
                menu(ctx)?;
                continue;
            }
            _ => {}
        }
        let Ok(words) = split(&line) else {
            writeln!(io::stderr(), "{}", ctx.locale.text("Unclosed quote.", "引号未闭合。"))?;
            continue;
        };
        let mut cli = if let Ok(number) = line.trim().parse::<u8>() {
            let group = match home_flow::shortcut(number, ctx).await {
                Ok(Some(group)) => group,
                Ok(None) => {
                    menu(ctx)?;
                    continue;
                }
                Err(error) => {
                    terminal::failure(error, false, ctx);
                    continue;
                }
            };
            Cli {
                group: Some(group),
                profile: Default::default(),
                json: false,
                no_input: false,
                no_wait,
                details: ctx.details,
            }
        } else {
            let Ok(cli) = execution::parse(&argv(words), ctx.locale) else {
                continue;
            };
            cli
        };
        if matches!(cli.group, Some(Group::Shell)) {
            execution::invalid(
                ctx.locale.text("Already in the shell.", "已在交互会话中。"),
                cli.json,
                ctx,
            );
            continue;
        }
        if cli.profile.data_dir.is_some() {
            execution::invalid(
                ctx.locale.text(
                    "Start a new session to change the profile.",
                    "请在新会话中指定数据目录。",
                ),
                cli.json,
                ctx,
            );
            continue;
        }
        editor.add_history_entry(line.as_str())?;
        cli.no_wait |= no_wait;
        let mut call = ctx.clone();
        call.details |= cli.details;
        if execution::local(&cli, &call).is_some() {
            continue;
        }
        let may_change_language = matches!(cli.group, Some(Group::Language { .. } | Group::Setup(_)));
        execution::execute(cli, call).await;
        if may_change_language
            && let Some(saved) = preferences::load(&lianyin_share::data_dir())?
            && saved != ctx.locale
        {
            ctx.locale = saved;
            editor.set_helper(Some(Completion(RefCell::new(locale::command(saved)))));
            menu(ctx)?;
        }
    }
    Ok(())
}
