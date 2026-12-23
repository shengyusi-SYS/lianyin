use std::{
    io::{self, Read},
    path::PathBuf,
};

use super::args::CollectionPageArgs;
use clap::{Args, Subcommand, ValueEnum};
use lianyin_local_ipc::contract::{CliError, CliErrorCode, SourceCommand};
use lianyin_share::structs::external_source::{
    ExternalSourceConnection, ExternalSourceKind, UpdateExternalSourceAuthInvoke,
};

#[derive(Debug, Args)]
#[command(
    after_help = "Example connection and scope selection:\n  lianyinctl source add --kind webdav --name \"Music server\" --url <URL> --username <USER>\n  lianyinctl source browse --source-id <SOURCE-ID>\n  lianyinctl library add-external --source-id <SOURCE-ID> --webdav-path <PATH>\n\nUse --kind navidrome and --music-folder-id <FOLDER-ID> for Navidrome.\nA terminal prompts for a hidden password; non-interactive calls require --password-stdin or --password-file."
)]
pub(super) struct SourceArgs {
    #[command(subcommand)]
    command: SourceSubcommand,
}

#[derive(Debug, Subcommand)]
enum SourceSubcommand {
    /// List saved connections without authentication data.
    List(CollectionPageArgs),
    /// Check a connection without saving it.
    Check(ConnectionArgs),
    /// Save a verified connection. Use source browse before selecting a library scope.
    Add {
        #[arg(long)]
        name: String,
        #[command(flatten)]
        connection: ConnectionArgs,
    },
    /// Browse one level of directories or music folders.
    Browse {
        #[arg(long)]
        source_id: String,
        #[arg(long)]
        path: Option<String>,
        #[command(flatten)]
        page: CollectionPageArgs,
    },
    /// Verify and replace the password for this source and all its bound libraries.
    UpdateAuth {
        #[arg(long)]
        source_id: String,
        #[command(flatten)]
        password: PasswordInput,
    },
    /// Remove an unused connection; remove its libraries first.
    Remove {
        #[arg(long)]
        source_id: String,
    },
}

#[derive(Debug, Args)]
struct ConnectionArgs {
    #[arg(long, value_enum)]
    kind: SourceKind,
    #[arg(long)]
    url: String,
    #[arg(long)]
    username: String,
    #[command(flatten)]
    password: PasswordInput,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum SourceKind {
    Webdav,
    Navidrome,
}

#[derive(Debug, Args)]
struct PasswordInput {
    /// Read the password from stdin until EOF instead of prompting.
    #[arg(long, conflicts_with = "password_file")]
    password_stdin: bool,
    /// Read a UTF-8 password file; one final LF or CRLF is removed.
    #[arg(long, conflicts_with = "password_stdin")]
    password_file: Option<PathBuf>,
}

impl PasswordInput {
    fn read(self, locale: super::preferences::Locale, interactive: bool) -> Result<String, CliError> {
        let input = if let Some(path) = self.password_file {
            std::fs::read_to_string(path)
        } else if self.password_stdin {
            let mut input = String::new();
            io::stdin().read_to_string(&mut input).map(|_| input)
        } else if interactive {
            // rpassword owns platform terminal mode and restores echo on exit.
            return prompt_password(locale).map_err(|error| input_error(format!("could not read password: {error}")));
        } else {
            return Err(input_error(
                "password required: use --password-stdin or --password-file in non-interactive mode",
            ));
        };
        let mut password = input.map_err(|error| input_error(format!("could not read password input: {error}")))?;
        if password.ends_with('\n') {
            password.pop();
            if password.ends_with('\r') {
                password.pop();
            }
        }
        Ok(password)
    }
}

fn input_error(message: impl Into<String>) -> CliError {
    CliError::new(CliErrorCode::InvalidArgument, message)
}

impl ConnectionArgs {
    fn into_connection(
        self,
        locale: super::preferences::Locale,
        interactive: bool,
    ) -> Result<ExternalSourceConnection, CliError> {
        Ok(ExternalSourceConnection {
            kind: match self.kind {
                SourceKind::Webdav => ExternalSourceKind::WebDav,
                SourceKind::Navidrome => ExternalSourceKind::Navidrome,
            },
            server_url: self.url,
            username: self.username,
            password: self.password.read(locale, interactive)?,
            music_folder_id: None,
        })
    }
}

impl SourceArgs {
    pub(super) fn into_command(
        self,
        locale: super::preferences::Locale,
        interactive: bool,
    ) -> Result<SourceCommand, CliError> {
        Ok(match self.command {
            SourceSubcommand::List(page) => SourceCommand::List(page.into_page()),
            SourceSubcommand::Check(connection) => SourceCommand::Check {
                connection: connection.into_connection(locale, interactive)?,
            },
            SourceSubcommand::Add { name, connection } => SourceCommand::Add {
                name,
                connection: connection.into_connection(locale, interactive)?,
            },
            SourceSubcommand::Browse { source_id, path, page } => SourceCommand::Browse {
                source_id,
                path,
                page: page.into_page(),
            },
            SourceSubcommand::UpdateAuth { source_id, password } => {
                SourceCommand::UpdateAuth(UpdateExternalSourceAuthInvoke {
                    source_id,
                    password: password.read(locale, interactive)?,
                })
            }
            SourceSubcommand::Remove { source_id } => SourceCommand::Remove { source_id },
        })
    }
}

pub(super) fn prompt_password(locale: super::preferences::Locale) -> std::io::Result<String> {
    rpassword::prompt_password(locale.text("Source password: ", "来源服务密码："))
}
