//! One invocation path for a single command and each line of the interactive session.
use super::*;

pub(super) fn parse(arguments: &[std::ffi::OsString], language: preferences::Locale) -> Result<Cli, ExitCode> {
    let mut command = locale::command(language);
    let parsed = command.try_get_matches_from_mut(arguments).and_then(|matches| {
        if LOCAL_PREVIEW {
            // A hidden command is still parsable by Clap. Reject it before opening a profile or contacting a host.
            let mut node = &command;
            let mut args = &matches;
            while let Some((name, child)) = args.subcommand() {
                node = node.find_subcommand(name).expect("matched command");
                if node.is_hide_set() {
                    return Err(clap::Error::raw(
                        clap::error::ErrorKind::InvalidSubcommand,
                        language.text("This command requires the full edition.", "此命令需要完整版。"),
                    ));
                }
                args = child;
            }
        }
        Cli::from_arg_matches(&matches)
    });
    match parsed {
        Ok(cli) => Ok(cli),
        Err(error)
            if matches!(
                error.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) =>
        {
            let _ = error.print();
            Err(ExitCode::SUCCESS)
        }
        Err(error) => {
            if arguments.iter().any(|argument| argument == "--json") {
                return Err(render(
                    invalid_cli_response(Uuid::now_v7().to_string(), &error),
                    true,
                    None,
                    &output::Context::default(),
                ));
            }
            let exit = error.exit_code().clamp(1, u8::MAX.into()) as u8;
            if language == preferences::Locale::Chinese {
                let _ = writeln!(std::io::stderr(), "命令参数有误，请按下方说明或 --help 调整。");
            }
            let _ = error.print();
            Err(ExitCode::from(exit))
        }
    }
}

pub(super) fn local(cli: &Cli, ctx: &output::Context) -> Option<ExitCode> {
    match &cli.group {
        Some(Group::Commands { path }) => Some(discovery::commands(path, cli.json, ctx)),
        Some(Group::Completions { shell }) => Some(discovery::completions(*shell, cli.json, ctx)),
        Some(Group::Setup(SetupArgs {
            command: Some(SetupSubcommand::Terms { language }),
        })) => {
            let language = language.as_deref().unwrap_or(ctx.locale.code());
            let text = lianyin_share::license::terms(language);
            Some(if cli.json {
                render(
                    CliResponse::success(
                        Uuid::now_v7().to_string(),
                        json!({
                            "license_version":lianyin_share::license::LICENSE_VERSION,"language":language,"terms":text
                        }),
                    ),
                    true,
                    None,
                    ctx,
                )
            } else if writeln!(std::io::stdout().lock(), "{text}").is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        _ => None,
    }
}

pub(super) fn invalid(message: &str, json: bool, ctx: &output::Context) -> ExitCode {
    render(
        CliResponse::failure(
            Uuid::now_v7().to_string(),
            CliError::new(CliErrorCode::InvalidArgument, message),
        ),
        json,
        None,
        ctx,
    )
}

pub(super) async fn execute(cli: Cli, ctx: output::Context) -> ExitCode {
    let request_id = Uuid::now_v7().to_string();
    if let Err(error) = cli.validate_wait() {
        return render(invalid_cli_response(request_id, &error), cli.json, None, &ctx);
    }
    let interactive = cli.interactive();
    match &cli.group {
        Some(Group::Status) | None => return overview::run(&ctx, cli.json).await,
        Some(Group::Capabilities) => return discovery::capabilities(cli.json, &ctx).await,
        Some(Group::Language { .. } | Group::Setup(SetupArgs { command: None })) => {
            return wizard::run(&cli, &ctx).await;
        }
        _ => {}
    }
    if let Some(Group::Service(ServiceArgs { command })) = &cli.group
        && let Some(action) = host::Action::from_command(command)
    {
        let mut response = host::run(action, &ctx).await;
        if matches!(command, ServiceSubcommand::Restart { wait: true })
            && response.ok
            && !matches!(host::phase(&response), Some("ready" | "setup_required"))
        {
            response = CliResponse::failure(
                response.request_id,
                CliError::new(
                    CliErrorCode::Unavailable,
                    ctx.locale.text(
                        "Host did not restart successfully. Check service status.",
                        "重启未完成，请查询 service status。",
                    ),
                ),
            );
        }
        return render(
            response,
            cli.json,
            Some(&CliCommand::Service(ServiceCommand::Status)),
            &ctx,
        );
    }

    let wait_stop = matches!(
        &cli.group,
        Some(Group::Service(ServiceArgs {
            command: ServiceSubcommand::Stop { wait: true }
        }))
    );
    let wait_scan = matches!(&cli.group,Some(Group::Library(args)) if args.wait_for_scan());
    if interactive && home_flow::needs_host(&cli.group) {
        if let Err(error) = wizard::prepare_task(&ctx).await {
            return terminal::failure(error, false, &ctx);
        }
    }
    if let Some(Group::Pair(PairArgs {
        command: PairSubcommand::Start { endpoint_id },
    })) = &cli.group
    {
        if interactive && !cli.no_wait {
            return match connect_flow::pair(&ctx, endpoint_id.as_deref()).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => terminal::failure(error, false, &ctx),
            };
        }
    }
    if interactive
        && let Some(Group::Pair(PairArgs {
            command: PairSubcommand::Confirm(args),
        })) = &cli.group
    {
        return match connect_flow::confirm(&ctx, args, cli.no_wait).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => terminal::failure(error, false, &ctx),
        };
    }
    let wait_options = match &cli.group {
        Some(Group::Update(args)) => args.wait_options(),
        Some(Group::Library(args)) => args.wait_options(),
        Some(Group::Commercial(args)) => args.wait_options(),
        _ => None,
    };
    let (login_start_only, login_wait) = match &cli.group {
        Some(Group::Commercial(args)) => (args.login_start_only(), args.login_wait().map(str::to_owned)),
        _ => (false, None),
    };
    let selection = interactive && matches!(&cli.group, Some(Group::Library(args)) if args.needs_source_selection());
    let guided = if interactive {
        match &cli.group {
            Some(Group::Control(command)) if command.needs_selection() => {
                let (zone, host) = command.selection_target();
                Some(playback_flow::play(&ctx, zone, host).await)
            }
            Some(Group::Playback(args)) if args.needs_selection() => {
                let (zone, host) = args.selection_target();
                Some(playback_flow::play(&ctx, zone, host).await)
            }
            Some(Group::Queue(args)) if args.needs_selection() => Some(queue_flow::select(args, &ctx).await),
            Some(Group::Output(args)) if args.needs_selection() => Some(audio_output::select(args, &ctx).await),
            Some(Group::Zone(args)) if args.needs_selection() => Some(zone_flow::run(args, &ctx).await),
            _ => None,
        }
    } else {
        None
    };
    let selected = if let Some(result) = guided {
        match result {
            Ok(Some(command)) => Some(command),
            Ok(None) => return ExitCode::SUCCESS,
            Err(error) => return terminal::failure(error, cli.json, &ctx),
        }
    } else if selection {
        match library_flow::select(&ctx).await {
            Ok(Some(command)) => Some(command),
            Ok(None) => return ExitCode::SUCCESS,
            Err(error) => return terminal::failure(error, cli.json, &ctx),
        }
    } else {
        None
    };
    let command = match selected
        .map(Ok)
        .unwrap_or_else(|| to_contract(cli.group, ctx.locale, interactive))
    {
        Ok(command) => command,
        Err(error) => return render(CliResponse::failure(request_id, error), cli.json, None, &ctx),
    };
    if let Some(options) = wait_options {
        let target = match &command {
            CliCommand::Update(UpdateCommand::Status { target }) => wait::Target::Update(target.clone()),
            CliCommand::Commercial(CommercialCommand::ActivationStatus) => wait::Target::AssistedActivation,
            CliCommand::Library(LibraryCommand::ScanStatus {
                library_id: Some(id), ..
            }) => wait::Target::LocalScan(id.clone()),
            _ => {
                return render(
                    internal_failure(request_id, "wait requires a status command"),
                    cli.json,
                    Some(&command),
                    &ctx,
                );
            }
        };
        return observe(target, options, request_id, &ctx, cli.json, interactive && !cli.no_wait).await;
    }
    let mut response = if let Some(attempt_id) = login_wait {
        wait_commercial_login(request_id.clone(), attempt_id, 0, None, None, false, send_cli_command).await
    } else if matches!(&command, CliCommand::Service(ServiceCommand::Status)) {
        service_status(request_id.clone()).await
    } else if matches!(&command, CliCommand::Commercial(CommercialCommand::LoginStart)) {
        if login_start_only || cli.no_wait {
            start_commercial_login(request_id.clone(), send_cli_command, |reminder| {
                if reminder.is_some() {
                    let _ = writeln!(
                        std::io::stderr(),
                        "{}",
                        ctx.locale.text(
                            COMMERCIAL_ACCOUNT_SWITCH_REMINDER_EN,
                            "切换账号将覆盖原账号授权，原账号的设备名额仍需在设备管理中释放。"
                        )
                    );
                }
            })
            .await
            .1
        } else {
            commercial_login(request_id.clone(), &ctx).await
        }
    } else {
        send_cli_command(request_id.clone(), command.clone()).await
    };

    if response.ok && wait_stop {
        let finished = host::wait_stopped(response).await;
        return render(
            finished,
            cli.json,
            Some(&CliCommand::Service(ServiceCommand::Status)),
            &ctx,
        );
    }
    if response.ok && wait_scan {
        let receipt = response
            .data
            .as_ref()
            .and_then(|data| wait::receipts(&command, data).ok()?.pop());
        let Some((target, id)) = receipt else {
            return render(
                internal_failure(request_id, "Missing scan receipt"),
                cli.json,
                Some(&command),
                &ctx,
            );
        };
        let options = wait::WaitOptions {
            timeout: std::time::Duration::from_secs(300),
            expected_id: Some(id),
        };
        return observe(target, options, request_id, &ctx, cli.json, interactive).await;
    }
    if let Some(result) = audio_input_flow::run(&command, &mut response, cli.no_wait, cli.json, &ctx).await {
        return ExitCode::from(output::write_wait_result(
            &mut std::io::stdout().lock(),
            &mut std::io::stderr().lock(),
            &result,
            cli.json,
            &command,
            &ctx,
        ));
    }

    if interactive
        && !cli.no_wait
        && (selection || !matches!(&command, CliCommand::Library(LibraryCommand::ScanStatus { .. })))
    {
        match wait::observe_submission(&command, &response, &ctx).await {
            Ok(Some(exit)) => return exit,
            Ok(None) => {}
            Err(error) => return terminal::failure(error, cli.json, &ctx),
        }
    }
    present(command, response, cli.json, ctx).await
}

async fn observe(
    target: wait::Target,
    options: wait::WaitOptions,
    request_id: String,
    ctx: &output::Context,
    json: bool,
    review: bool,
) -> ExitCode {
    let command = target.command();
    if !json {
        let _ = writeln!(
            std::io::stderr().lock(),
            "{}",
            ctx.locale.text(
                "Waiting… Ctrl-C ends this wait; work continues in the background.",
                "正在等待… Ctrl-C 结束等待，后台任务继续运行。"
            )
        );
    }
    let timeout = options.timeout;
    let result = wait::run(ctx, request_id, target.clone(), options, json).await;
    let bound_id = result.bound_id.clone();
    let result = if review {
        match wait::finish_review(result, &target, ctx, timeout).await {
            Ok(result) => result,
            Err(error) => {
                if let Some(id) = &bound_id {
                    let _ = wait::resume(&[(target.clone(), id.clone())], ctx);
                }
                return terminal::failure(error, json, ctx);
            }
        }
    } else {
        result
    };
    if !json && matches!(result.exit, 3 | 130) {
        if let Some(id) = bound_id {
            let _ = wait::resume(&[(target, id)], ctx);
        }
    }
    return ExitCode::from(output::write_wait_result(
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
        &result,
        json,
        &command,
        ctx,
    ));
}

async fn present(command: CliCommand, response: CliResponse, json: bool, ctx: output::Context) -> ExitCode {
    let mut display_ctx = ctx;
    if !json && response.ok {
        if matches!(&command, CliCommand::Zone(ZoneCommand::Details { .. })) {
            if let Ok(Ok(names)) =
                tokio::time::timeout(std::time::Duration::from_millis(500), connect_flow::known_peer_names()).await
            {
                display_ctx.member_names = names;
            }
        }
        if matches!(&command, CliCommand::Zone(ZoneCommand::List(_))) {
            if let Ok(Ok((devices, viewer))) =
                tokio::time::timeout(std::time::Duration::from_millis(500), zone_flow::outputs()).await
            {
                let items: Vec<_> = devices
                    .into_iter()
                    .map(|device| (device.id.clone(), audio_output::label(&device, viewer, &display_ctx)))
                    .collect();
                let labels = terminal::distinct_labels(&items, display_ctx.details);
                display_ctx.output_names = items.into_iter().map(|(id, _)| id).zip(labels).collect();
            }
        }
        let show_region = response.data.as_ref().is_some_and(|data| match &command {
            CliCommand::Playback(_) => matches!(data["status"].as_str(), Some("handled" | "prepared")),
            #[cfg(feature = "desktop-audio-routing")]
            CliCommand::Settings(lianyin_local_ipc::contract::SettingsCommand::Capture { .. }) => data
                .pointer("/source/default_zone_id")
                .is_some_and(serde_json::Value::is_string),
            _ => false,
        });
        if show_region {
            if let Ok(Ok(regions)) =
                tokio::time::timeout(std::time::Duration::from_millis(500), zone_flow::regions()).await
            {
                let items: Vec<_> = regions
                    .into_iter()
                    .filter_map(|zone| Some((zone["id"].as_str()?.to_owned(), zone["name"].as_str()?.to_owned())))
                    .collect();
                let labels = terminal::distinct_labels(&items, false);
                display_ctx.region_names = items.into_iter().map(|(id, _)| id).zip(labels).collect();
            }
        }
    }
    render(response, json, Some(&command), &display_ctx)
}
