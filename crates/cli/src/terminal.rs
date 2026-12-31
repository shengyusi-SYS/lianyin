use super::preferences::Locale;
use anyhow::{Result, anyhow};
use lianyin_local_ipc::contract::{CliCommand, CliResponse};
use rustyline::{DefaultEditor, error::ReadlineError};
use std::{
    io::{self, Write},
    process::ExitCode,
};

#[derive(Debug, thiserror::Error)]
#[error("CLI request failed")]
pub(super) struct RequestFailed(pub(super) CliResponse);

#[derive(Debug, thiserror::Error)]
#[error("CLI command ended")]
struct CommandExit(ExitCode);

pub(super) fn rendered(exit: ExitCode) -> Result<()> {
    if exit == ExitCode::SUCCESS {
        Ok(())
    } else {
        Err(CommandExit(exit).into())
    }
}

pub(super) struct Terminal {
    pub(super) locale: Locale,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Pick {
    Item(usize),
    Next,
    Previous,
    Back,
    All,
}

pub(super) fn distinct_labels(items: &[(String, String)], details: bool) -> Vec<String> {
    items
        .iter()
        .map(|(id, label)| {
            if details || items.iter().filter(|(_, other)| other == label).count() > 1 {
                format!("{label} ({id})")
            } else {
                label.clone()
            }
        })
        .collect()
}

fn pick(answer: &str, count: usize, more: bool, previous: bool, whole: bool) -> Option<Pick> {
    match answer {
        "0" => Some(Pick::Back),
        "n" if more => Some(Pick::Next),
        "b" if previous => Some(Pick::Previous),
        "a" if whole => Some(Pick::All),
        _ => answer
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .filter(|&n| n < count)
            .map(Pick::Item),
    }
}

impl Terminal {
    pub(super) fn new(locale: Locale) -> Self {
        Self { locale }
    }

    pub(super) async fn choose(&mut self, labels: &[String], more: bool, whole: bool) -> Result<Pick> {
        self.choose_page(labels, more, false, whole).await
    }

    pub(super) async fn choose_page(
        &mut self,
        labels: &[String],
        more: bool,
        previous: bool,
        whole: bool,
    ) -> Result<Pick> {
        self.choose_inner(labels, more, previous, whole, self.locale.text("0 Back", "0 返回"))
            .await
    }

    pub(super) async fn choose_with_exit(
        &mut self,
        labels: &[String],
        more: bool,
        whole: bool,
        exit: &str,
    ) -> Result<Pick> {
        self.choose_inner(labels, more, false, whole, exit).await
    }

    async fn choose_inner(
        &mut self,
        labels: &[String],
        more: bool,
        previous: bool,
        whole: bool,
        exit: &str,
    ) -> Result<Pick> {
        for (index, label) in labels.iter().enumerate() {
            writeln!(io::stdout(), "{}. {label}", index + 1)?;
        }
        if labels.is_empty() {
            writeln!(io::stdout(), "{}", self.locale.text("No items.", "暂无内容。"))?;
        }
        let mut actions = vec![exit];
        if more {
            actions.push(self.locale.text("n Next page", "n 下一页"));
        }
        if previous {
            actions.push(self.locale.text("b Previous page", "b 上一页"));
        }
        if whole {
            actions.push(self.locale.text("a Play all", "a 播放全部"));
        }
        writeln!(io::stdout(), "{}", actions.join(" · "))?;
        loop {
            let answer = self.ask("Choose", "选择", None).await?;
            if let Some(choice) = pick(&answer, labels.len(), more, previous, whole) {
                return Ok(choice);
            }
            writeln!(
                io::stdout(),
                "{}",
                self.locale
                    .text("Enter a listed number or action.", "请输入列表中的序号或操作。")
            )?;
        }
    }
    pub(super) async fn ask(
        &mut self,
        english: &'static str,
        chinese: &'static str,
        default: Option<&str>,
    ) -> Result<String> {
        let label = self.locale.text(english, chinese);
        let prompt = match default {
            Some(value) => format!("{label} [{value}]: "),
            None => format!("{label}: "),
        };
        // Use the same terminal discipline as shell. No detached stdin read
        // can consume the next command after a cancelled question.
        let answer = match DefaultEditor::new()?.readline(&prompt) {
            Ok(answer) => answer,
            Err(ReadlineError::Interrupted | ReadlineError::Eof) => {
                return Err(io::Error::from(io::ErrorKind::Interrupted).into());
            }
            Err(error) => return Err(error.into()),
        };
        let value = answer.trim();
        Ok(if value.is_empty() {
            default.unwrap_or("").to_owned()
        } else {
            value.to_owned()
        })
    }

    pub(super) async fn yes(
        &mut self,
        english: &'static str,
        chinese: &'static str,
        default: Option<bool>,
    ) -> Result<bool> {
        loop {
            let answer = self
                .ask(english, chinese, default.map(|yes| if yes { "y" } else { "n" }))
                .await?;
            match answer.to_ascii_lowercase().as_str() {
                "y" | "yes" | "是" => return Ok(true),
                "n" | "no" | "否" => return Ok(false),
                _ => writeln!(io::stdout(), "{}", self.locale.text("Enter y or n.", "请输入 y 或 n。"))?,
            }
        }
    }

    pub(super) async fn choose_language(&mut self) -> Result<Locale> {
        loop {
            let answer = self
                .ask(
                    "Language / 语言: 1 中文, 2 English",
                    "Language / 语言: 1 中文, 2 English",
                    None,
                )
                .await?;
            match answer.as_str() {
                "1" | "zh-CN" => return Ok(Locale::Chinese),
                "2" | "en" => return Ok(Locale::English),
                _ => writeln!(io::stdout(), "1 / 2")?,
            }
        }
    }
}

async fn request(command: CliCommand) -> Result<CliResponse> {
    let response = super::send_cli_command(uuid::Uuid::now_v7().to_string(), command).await;
    if !response.ok {
        return Err(RequestFailed(response).into());
    }
    Ok(response)
}

pub(super) async fn query(command: CliCommand) -> Result<serde_json::Value> {
    request(command)
        .await?
        .data
        .ok_or_else(|| anyhow!("missing CLI response data"))
}

pub(super) async fn submit_and_observe(command: CliCommand, ctx: &super::output::Context) -> Result<()> {
    let response = request(command.clone()).await?;
    let exit = match super::wait::observe_submission(&command, &response, ctx).await? {
        Some(exit) => exit,
        None => super::render(response, false, Some(&command), ctx),
    };
    rendered(exit)
}

pub(super) fn failure(error: anyhow::Error, json: bool, ctx: &super::output::Context) -> ExitCode {
    if let Some(exit) = error.downcast_ref::<CommandExit>() {
        return exit.0;
    }
    if error
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::Interrupted)
    {
        return ExitCode::from(130);
    }
    if let Some(rejected) = error.downcast_ref::<RequestFailed>() {
        return super::render(rejected.0.clone(), json, None, ctx);
    }
    super::render(
        CliResponse::failure(
            uuid::Uuid::now_v7().to_string(),
            lianyin_local_ipc::contract::CliError::new(
                lianyin_local_ipc::contract::CliErrorCode::Unavailable,
                error.to_string(),
            ),
        ),
        json,
        None,
        ctx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_ux_selection_never_defaults_to_the_only_candidate() {
        assert_eq!(pick("", 1, false, false, false), None);
        assert_eq!(pick("1", 1, false, false, false), Some(Pick::Item(0)));
        assert_eq!(pick("0", 1, false, false, false), Some(Pick::Back));
        assert_eq!(pick("b", 1, false, true, false), Some(Pick::Previous));
        assert_eq!(pick("b", 1, false, false, false), None);
    }

    #[test]
    fn cli_connect_flow_preserves_interrupted_nested_observation_exit() {
        let error = rendered(ExitCode::from(130)).unwrap_err();
        assert_eq!(
            failure(error, false, &super::super::output::Context::default()),
            ExitCode::from(130)
        );
    }
}
