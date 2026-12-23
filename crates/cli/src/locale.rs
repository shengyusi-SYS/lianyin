use clap::CommandFactory;

use super::{args::Cli, preferences::Locale};

pub(super) fn activation_phase(
    locale: Locale,
    phase: lianyin_share::structs::commercial_authorization::AssistedActivationPhase,
) -> &'static str {
    use lianyin_share::structs::commercial_authorization::AssistedActivationPhase as Phase;
    match phase {
        Phase::Waiting => locale.text("Waiting", "等待协助设备"),
        Phase::AccountRequired => locale.text("AccountRequired", "等待协助设备登录"),
        Phase::ConfirmAccount => locale.text("ConfirmAccount", "等待确认账号"),
        Phase::Processing => locale.text("Processing", "正在处理"),
        Phase::CredentialSent => locale.text("CredentialSent", "激活凭据已发送"),
        Phase::Installed => locale.text("Installed", "已安装激活"),
        Phase::Failed => locale.text("Failed", "激活失败"),
    }
}

// Select the message before interpolation: names, paths and technical details
// are values, never input to translation.
macro_rules! message {
    ($ctx:expr, $english:literal, $chinese:literal $(, $value:expr)* $(,)?) => {
        match $ctx.locale {
            crate::preferences::Locale::English => format!($english $(, $value)*),
            crate::preferences::Locale::Chinese => format!($chinese $(, $value)*),
        }
    };
}
pub(super) use message;

pub(super) fn resolve(arguments: &[std::ffi::OsString]) -> anyhow::Result<Locale> {
    // Reuse the command model, but collect help/version as flags so selecting
    // the presentation language does not itself print help or run a command.
    fn probe(mut command: clap::Command) -> clap::Command {
        command = command
            .disable_help_flag(true)
            .disable_version_flag(true)
            .disable_help_subcommand(true);
        for child in command.get_subcommands_mut() {
            *child = probe(child.clone());
        }
        command
    }
    let command = probe(Cli::command())
        .ignore_errors(true)
        .arg(
            clap::Arg::new("help")
                .long("help")
                .short('h')
                .global(true)
                .action(clap::ArgAction::SetTrue),
        )
        .arg(
            clap::Arg::new("version")
                .long("version")
                .short('V')
                .global(true)
                .action(clap::ArgAction::SetTrue),
        );
    let matches = command.try_get_matches_from(arguments)?;
    let profile = lianyin_share::resolve_data_dir(matches.get_one::<std::path::PathBuf>("data_dir").cloned());
    Ok(super::preferences::load(&profile)?
        .unwrap_or_else(|| Locale::from_system(&sys_locale::get_locale().unwrap_or_default())))
}

pub(super) fn command(locale: Locale) -> clap::Command {
    let mut command = Cli::command();
    if locale == Locale::Chinese {
        command.build();
        command = chinese(command, "");
    }
    if crate::LOCAL_PREVIEW {
        command = local_preview(command, locale);
    }
    command
}

// Keep help, interactive completion and JSON discovery on the same command tree.
fn local_preview(command: clap::Command, locale: Locale) -> clap::Command {
    let about = locale.text(
        "Manage libraries and playback in the 涟音LianYin local preview",
        "涟音LianYin 单机预览版 · 管理曲库与播放",
    );
    command.about(about).long_about(about).after_help(locale.text(
        "Add a folder: lianyinctl library add\nPlay music: lianyinctl play\nStatus: lianyinctl status\nLicense: lianyinctl setup terms",
        "添加曲库：lianyinctl library add\n播放：lianyinctl play\n状态：lianyinctl status\n许可：lianyinctl setup terms",
    )).mut_subcommands(|mut group| {
        let hidden: &[&str] = match group.get_name() {
            "account" | "network" | "subscription" | "node" | "pair" | "access" => return group.hide(true),
            "setup" => {
                group = group.subcommand_required(true).arg_required_else_help(true).after_help("lianyinctl setup terms");
                &["status", "set-permission", "set-name", "set-sharing", "complete"]
            }
            "settings" => &["set-sharing"],
            "library" => &["set-shared"],
            "resource" => &["share"],
            "playlist" => &["share", "remote", "favorite", "sync", "unfavorite"],
            "output" => &["pending", "join-policy", "set-join-policy", "set-auto-approve", "set-auto-restore",
                "claim", "release", "respond", "cancel-claim", "force-release", "revoke-sharing"],
            "zone" => {
                group = group.after_help("lianyinctl zone list\nlianyinctl zone create <NAME>");
                &["directory", "joined", "details", "join", "invite", "peer-policy", "set-peer-policy", "join-status",
                    "respond-join", "cancel-join", "pending", "capabilities", "remove-member", "leave", "set-transport"]
            }
            _ => &[],
        };
        let label = match group.get_name() {
            "setup" => Some(locale.text("Read the source license", "查看源码许可")),
            "settings" => Some(locale.text("Manage local preferences", "管理本机偏好")),
            "library" => Some(locale.text("Manage local and external libraries, scans and tracks", "管理本地和外部曲库、扫描与曲目")),
            "resource" => Some(locale.text("Manage audio sources", "管理音源")),
            "playlist" => Some(locale.text("Manage, import and export playlists", "管理、导入和导出歌单")),
            "output" => Some(locale.text("Manage local audio outputs", "管理本机音频输出")),
            "update" => Some(locale.text("Update external catalogs", "更新外部来源资料")),
            _ => None,
        };
        if let Some(label) = label {
            group = group.about(label).long_about(label);
        }
        let parent = group.get_name().to_owned();
        group.mut_subcommands(|child| {
            if hidden.contains(&child.get_name()) {
                return child.hide(true);
            }
            let label = match (parent.as_str(), child.get_name()) {
                ("settings", "status") => locale.text("Show local preferences and restart requirements", "查询本机偏好与重启要求"),
                ("resource", "list") => locale.text("List local audio sources", "查看本机音源"),
                ("output", "list") => locale.text("List local outputs and their settings", "查看本机音频输出及设置"),
                ("output", "usage") => locale.text("Show regions using an output", "查看使用此输出的区域"),
                ("library", "set-auto-update") => locale.text("Change automatic updates for an external library", "设置外部曲库是否自动更新"),
                ("library", "scan") => locale.text("Rescan a library", "重新扫描曲库"),
                ("library", "scan-wait") => return child.after_help(locale.text(
                    "Exit codes are 0 for success, 5 for stopped or failed, 3 for timeout or an unavailable result, and 130 for interruption.\nA follow-up scan can replace the original result. Check the latest activity with library scan-status --library-id <ID>. Use update wait for external libraries.",
                    "退出码 0 表示成功，5 表示已停止或存在失败，3 表示超时或结果不可用，130 表示中断。\n后续复查可能覆盖首次扫描结果。用 library scan-status --library-id <ID> 查看最新状态。外部曲库使用 update wait。",
                )),
                ("update", "start") => locale.text("Update an external catalog. For local files use library scan", "更新外部曲库。本机文件使用 library scan"),
                _ => return child,
            };
            child.about(label).long_about(label)
        })
    })
}

fn chinese(mut command: clap::Command, path: &str) -> clap::Command {
    let about = match path {
        "" => "管理曲库、播放与设备共享",
        "commands" => "列出命令，或查看指定命令的参数",
        "capabilities" => "检查控制器与当前宿主能力",
        "completions" => "输出终端补全脚本",
        "shell" => "进入持续交互会话",
        "resource" => "管理和分享音源",
        "resource list" => "查看本机或已配对设备分享的音源",
        "resource add" => "保存音频文件或电台地址",
        "resource share" => "向已授权设备分享音源",
        "resource remove" => "移除已保存的音源",
        "playback" => "播放音乐与控制区域",
        "playback status" => "查看播放状态、选中队列与区域状态",
        "playback collections" => "查看本机及已收藏歌单",
        "playback collection-tracks" => "按歌单顺序查看曲目与条目 ID",
        "play" | "playback play" => "播放音乐、文件或管道输入的 PCM 音频",
        "playback inputs" => "查看区域的背景和叠加音频",
        "playback input" => "查看音频输入的状态与结果",
        "playback stop-input" => "停止指定音频输入",
        "resume" | "playback resume" => "继续当前区域的播放",
        "pause" | "playback pause" => "暂停当前区域的播放",
        "stop" | "playback stop" => "停止当前区域的播放",
        "toggle" | "playback toggle" => "切换播放或暂停，可指定区域",
        "next" | "playback next" => "切到下一首，可指定区域",
        "previous" | "playback previous" => "切到上一首，可指定区域",
        "seek" | "playback seek" => "设置播放位置，可指定区域",
        "volume" | "playback volume" => "调整区域总音量或单个输出的配比",
        "loop" | "playback loop" => "选择队列循环、单曲循环或播放一次",
        "order" | "playback order" => "选择顺序或随机播放",
        "queue" => "查看与编辑队列",
        "queue list" => "按工作区顺序查看区域队列",
        "queue tracks" => "按播放顺序查看条目，默认使用选中队列",
        "queue select" => "选择当前区域的队列，稍后可播放",
        "queue add" => "向选中或指定队列添加曲目",
        "queue remove" => "移除指定条目",
        "queue move" => "移动条目到指定位置",
        "queue rename" => "修改队列名称",
        "queue delete" => "删除队列",
        "queue reorder" => "调整队列在工作区中的位置",
        "queue clear-others" => "保留一个队列，清除当前区域的其它队列",
        "queue copy" => "将队列及当前顺序复制到指定区域",
        "queue save" => "将队列当前顺序保存为歌单",
        "output" => "管理音频输出、设置与占用",
        "output list" => "查看本机和远端音频输出及占用状态",
        "output pending" => "查看请求使用本机输出的设备",
        "output set-enabled" => "启用或停用本机输出",
        "output rename" => "修改本机输出名称，或清除昵称",
        "output set-delay" => "设置本机输出延迟补偿（0—5000 毫秒）",
        "output set-auto-approve" => "设置是否自动允许音频输出占用请求",
        "output set-auto-restore" => "设置本机输出是否自动恢复共享关系",
        "output claim" => "请求使用本机或远端输出",
        "output release" => "释放输出；本机输出将允许其它设备使用",
        "output respond" => "允许或拒绝输出使用请求",
        "output cancel-claim" => "取消已发出的输出使用请求",
        "output force-release" => "结束其它设备对本机输出的占用",
        "output revoke-sharing" => "撤销本机输出的共享",
        "zone" => "管理区域、音频输出与播放模式",
        "zone list" => "查看区域及当前选择",
        "zone create" => "创建区域，可同时加入本机输出",
        "zone rename" => "修改区域名称",
        "zone delete" => "删除区域",
        "zone select" => "选择常规播放控制使用的区域",
        "zone directory" => "查看可加入的区域",
        "zone joined" => "查看已加入的区域",
        "zone details" => "查看区域成员、权限和申请",
        "zone join" => "申请加入区域",
        "zone join-status" => "查看加入进展",
        "zone respond-join" => "同意或拒绝加入申请",
        "zone cancel-join" => "取消加入申请",
        "zone pending" => "查看待处理的加入申请",
        "zone capabilities" => "设置成员权限，替换原有权限",
        "zone remove-member" => "移除成员及其输出",
        "zone leave" => "退出区域",
        "zone add-output" => "向区域加入输出",
        "zone remove-output" => "从区域移除输出",
        "zone set-source" => "设置区域音源偏好",
        "zone set-transport" => "设置区域音频传输方式",
        "zone set-mixing" => "设置叠加时的背景音量或总延迟上限",
        "language" => "选择并记住 CLI 语言",
        "status" => "查看当前配置、宿主、曲库与活动概览",
        "service" => "查询服务状态、恢复启动、停止服务与调整日志",
        "service start" => "复用运行中的宿主，默认配置优先启动桌面版",
        "service restart" => "按当前运行方式重启",
        "service status" => "查询实际启动、就绪与关闭状态",
        "service retry" => "重试失败的启动，可先保存新的监听端口",
        "service stop" => "停止此配置的宿主；GUI 宿主也会关闭窗口",
        "service log-level" => "查询或设置运行日志等级",
        "setup" => "交互初始化；也可使用子命令逐项设置",
        "setup status" => "查询初始化进度与已保存选择",
        "setup set-name" | "settings set-name" => "保存此设备的显示名称",
        "setup set-sharing" => "选择初始化完成后是否开启网络共享",
        "setup set-permission" => "保存初始化权限选择",
        "setup terms" => "离线阅读条款，无需后端或账号",
        "setup complete" => "明确接受当前条款并完成初始化",
        "settings" => "管理名称、共享和默认更新策略",
        "settings status" => "查询设置、共享状态与重启要求",
        "settings set-sharing" => "保存网络共享设置，重启后生效",
        "settings set-update-policy" => "设置后续更新策略，保留人工修改",
        #[cfg(feature = "desktop-audio-routing")]
        "settings capture" => "查看本机音频捕获，设置开关或输出区域",
        "settings set-file-behavior" => "设置文件默认叠加或替换背景",
        "source" => "保存、检查和浏览 WebDAV 或 Navidrome 连接",
        "source list" => "查看已保存连接",
        "source check" => "检查连接，不保存",
        "source add" => "验证并保存连接，随后浏览和选择曲库范围",
        "source browse" => "浏览一层目录或音乐文件夹",
        "source update-auth" => "验证并更新连接密码，供关联曲库共用",
        "source remove" => "移除不再被曲库使用的连接",
        "library" => "管理曲库、扫描、共享与曲目",
        "library list" => "浏览根曲库或指定曲库的直接子级",
        "library add" => "选择来源建立曲库；也可用 --path 直接添加目录",
        "library add-external" => "从已保存来源的指定范围建立曲库",
        "library set-scan-policy" => "修改本机根曲库扫描设置，保留未指定项",
        "library set-auto-update" => "设置外部曲库或订阅是否自动更新",
        "library set-shared" => "设置曲库共享范围，沿用网络及设备授权",
        "library remove" => "移除曲库关系，保留资料记录和原文件",
        "library scan" => "重扫已有曲库；本机进度用 scan-status，外部与订阅用 update status",
        "library scan-all" => "提交根曲库重扫，已在进行的扫描继续运行",
        "library scan-stop" => "停止本轮枚举，已提交资料工作继续排空；保留目录监听",
        "library scan-status" => "查询根扫描活动及结果，或分页查看根内容统计",
        "library scan-wait" => "等待本机扫描结束；Ctrl-C 只停止等待",
        "library tracks" => "浏览指定曲库或全部目录的曲目",
        "library search" => "按标题或艺术家搜索曲目",
        "subscription" => "浏览和订阅其它涟音设备的共享曲库",
        "subscription browse" => "浏览远端根曲库或指定曲库的直接子级",
        "subscription add" => "订阅选定远端曲库，重复添加复用本地曲库",
        "subscription remove" => "移除本地订阅，保留已采用资料及列表引用",
        "update" => "发起、等待和处理来源或订阅资料更新",
        "update start" => "发起或加入目录更新；本机文件使用 library scan",
        "update status" => "查询当前更新进度",
        "update wait" => "等待完成或需要决定；Ctrl-C 只停止等待",
        "update diff" => "分页查看当前资料差异",
        "update decide" => "处理本次剩余差异，保留人工修改",
        "update stop" => "停止更新，保留已保存结果",
        "update retry" => "重试保留的失败工作；重启或活动失效后用 update start",
        "node" => "查看本机身份、发现设备和建立连接",
        "node identity" => "查看本机公钥、名称及设备类型",
        "node discover" => "发现附近设备，本机激活前也可使用",
        "node list" => "查看已知设备和关系状态",
        "network" => "查看网络运行状态和设置偏好",
        "network status" => "对照当前监听、已保存偏好和跨网服务状态",
        "network set" => "一次保存多项网络偏好",
        "music" => "搜索曲目，查看文件、歌词或管理喜欢",
        "music search" => "按标题或艺术家搜索曲目",
        "music detail" => "查看曲目信息与本地文件",
        "music lyrics" => "按行分页读取歌词",
        "music liked" => "查看是否已喜欢",
        "music like" => "添加到我喜欢的音乐",
        "music unlike" => "从我喜欢的音乐移除",
        "playlist" => "管理独立歌单，导入导出或收藏远端歌单",
        "playlist list" => "列出本机和已收藏的歌单",
        "playlist details" => "查看歌单信息与可用操作",
        "playlist tracks" => "按歌单顺序查看曲目，加 --details 显示条目 ID",
        "playlist create" => "创建空歌单",
        "playlist edit" => "仅修改指定字段，传入空字符串清除简介或备注",
        "playlist delete" => "删除本地歌单",
        "playlist append" => "追加曲目到歌单",
        "playlist remove" => "按条目 ID 移除一项",
        "playlist move" => "移动到另一条目前后、最前或最后",
        "playlist share" => "设置歌单是否共享",
        "playlist import" => "预览导入文件，按返回的草稿 ID 确认或取消",
        "playlist confirm" => "保存导入草稿为歌单",
        "playlist cancel" => "放弃导入草稿",
        "playlist export" => "导出 M3U8 歌单",
        "playlist remote" => "查看指定设备共享的歌单",
        "playlist favorite" => "按远端歌单 ID 收藏",
        "playlist sync" => "按本机收藏 ID 开始同步",
        "playlist unfavorite" => "按本机收藏 ID 取消收藏",
        "storage" => "查看存储占用，管理缓存和保留偏好",
        "storage status" => "查看曲库、音频和封面缓存统计",
        "storage clear" => "清理可删除的缓存文件，保留占用中的文件及主库音频",
        "storage set" => "保存辅助资源偏好",
        "storage solidify" => "设置是否将下载的音频长期保留在主库",
        "node addresses" => "本机可供配对的地址",
        "node nickname" => "修改设备备注，传入空字符串可清空",
        "node probe" => "使用已保存地址重试连接离线设备",
        "node remove-address" => "移除指定设备的一条直连地址",
        "node block" => "屏蔽设备，已绑定的设备会同时解绑",
        "node unblock" => "取消屏蔽，回到陌生设备状态",
        "access update" => "修改已授予对方的权限",
        "access relinquish" => "放弃对方授予本机的访问权限",
        "access cancel" => "撤回本机发出的待处理请求",
        "node connect" => "通过提供的设备地址连接",
        "pair" => "发起、回应或取消设备配对",
        "pair start" => "发起配对，准备两台设备的比对代码",
        "pair confirm" => "确认两台设备显示相同的代码",
        "pair continue" => "继续本轮配对，不记录确认",
        "pair status" => "查看准确的配对结果",
        "pair cancel" => "取消指定配对请求",
        "access" => "申请、审批与撤销设备访问权限",
        "access request" => "按角色与关系向另一设备申请访问",
        "access pending" => "查看待处理请求",
        "access approve" => "批准请求的角色与关系",
        "access reject" => "拒绝指定请求",
        "access revoke" => "撤销设备现有访问权限",
        "account" => "登录账号和管理本机激活",
        "account status" => "查看账号、设备授权和下一步操作",
        "account login" => "使用显示的浏览器地址和短码登录",
        "account login start" => "开始设备码登录并返回地址和短码",
        "account login wait" => "等待指定登录完成",
        "account login cancel" => "取消指定登录",
        "account verify" => "在网页修改权益或设备后刷新授权",
        "account activate" => "使用当前账号激活本机，或请求其它设备帮助",
        "account start-trial" => "申请当前账号的试用",
        "account link" => "显示可在浏览器打开的管理地址",
        "account activation" => "查看、等待或取消本机的代激活请求",
        "account activation status" => "查询当前或最近的代激活请求",
        "account activation wait" => "等待本机完成激活安装",
        "account activation cancel" => "取消请求；已完成安装时返回安装结果",
        "account logout" => "退出此配置的账号会话",
        "help" => "显示命令帮助",
        _ => "查看命令选项",
    };
    command = command.about(about).long_about(about)
        .help_template("{about-with-newline}\n用法：{usage}\n\n{all-args}{after-help}")
        .subcommand_help_heading("命令")
        .after_help(match path {
            "" => Some("开始：lianyinctl setup\n曲库：lianyinctl library add\n设备：lianyinctl pair start\n播放：lianyinctl play\n日常状态：lianyinctl status\n维护：lianyinctl service --help\n\n使用 <命令组> <命令> --help 查看选项；--json 输出结构化结果。"),
            "playback" => Some("选曲：lianyinctl play\n暂停：lianyinctl pause\n查看：lianyinctl status"),
            "queue" => Some("添加：queue add\n移除：queue remove\n移动：queue move\n查看条目 ID：queue tracks --details"),
            "zone" => Some("创建区域：zone create 客厅\n选择区域：zone select\n加入共享区域：zone directory --host <承载端ID>，再用 zone join\n查看帮助：zone join --help"),
            "setup" => Some("运行 lianyinctl setup 进入向导。自动化可使用 status、set-name、set-sharing、set-permission、terms 和 complete 子命令。"),
            "language" => Some("lianyinctl language zh-CN\nlianyinctl language en\n不带语言参数时交互选择；设置保存在当前数据目录。"),
            "service" => Some("端口冲突：lianyinctl service retry --port auto\n启动后端：lianyinctl service start"),
            "settings" => Some("更新策略：accept-source 采用来源，keep-local 保留本地，ask 每次询问。修改只影响后续更新。"),
            "source" => Some("先 source add，再 source browse，最后 library add-external 选择范围。终端隐藏输入密码；非交互使用 --password-stdin 或 --password-file。"),
            "subscription" => Some("browse/add 使用远端曲库 ID；update/remove 使用返回的本地曲库 ID。"),
            "pair" => Some("在任一设备发起；两台设备分别查看 access pending，比对代码一致后各自确认。"),
            "update wait" => Some("退出码：0 完成；4 等待决定；5 部分失败或中止；3 等待超时/不可用；130 中断。JSON ok 只表示查询成功，更新结果由 phase/counts/failure 和退出码表达。"),
            "library scan-wait" => Some("退出码：0 扫描结算且无失败；5 已停止或存在失败；3 等待超时/不可用；130 中断。统计表示结算时的曲库内容；外部与订阅使用 update wait。"),
            _ => None,
        });
    let arguments: Vec<_> = command
        .get_arguments()
        .map(|arg| (arg.get_id().clone(), arg.get_index().is_some()))
        .collect();
    for (id, positional) in arguments {
        let description = match id.as_str() {
            "gui" => "启动桌面版（仅默认数据目录）",
            "headless" => "启动独立后端或托管服务",
            "data_dir" => "使用指定数据目录，默认使用现有应用目录",
            "details" => "显示 ID 与详细播放状态",
            "json" => "以单个 JSON 响应输出最终结果",
            "no_input" => "缺少参数时不进入交互",
            "wait" => "等待本次操作完成",
            "shell" => "终端类型",
            "no_wait" => "提交后立即返回，不等待后台任务",
            "help" => "显示帮助",
            "version" => "显示版本",
            "locale" | "language" => "语言代码",
            "name" => "显示名称",
            "ip_history_probe" => "后续探测使用历史地址",
            "congestion" => "本机发送拥塞控制算法，重启生效",
            "nat" => "跨网发现及 NAT 穿透，重启生效",
            "automatic_fetch" => "自动获取辅助资源",
            "retain_covers" => "保留仍被引用的封面",
            "cache" => "缓存类型",
            "host" if path == "node remove-address" => "已保存地址的主机部分",
            "enabled" => "是否启用",
            "zone"
                if matches!(
                    path,
                    "zone details"
                        | "zone join"
                        | "zone join-status"
                        | "zone respond-join"
                        | "zone cancel-join"
                        | "zone capabilities"
                        | "zone remove-member"
                        | "zone leave"
                ) =>
            {
                "区域 ID，使用 zone directory 或 zone joined 查看"
            }
            "zone" => "区域名称或 ID",
            "output" if matches!(path, "volume" | "playback volume") => "音频输出名称或 ID",
            "host" | "source_host" => "区域所在设备 ID",
            "source_zone" => "来源区域名称或 ID",
            "client" => "成员设备 ID",
            "membership_id" => "成员身份 ID，使用 zone details --details 查看",
            "request_id" if path.starts_with("zone ") => "加入申请 ID",
            "accept" => "true 同意，false 拒绝",
            "allow" if path == "zone capabilities" => "允许的操作，可重复指定；省略则仅查看",
            "device_ids" if path == "zone create" => "本机音频输出 ID",
            "device_id" if path.starts_with("output ") || matches!(path, "zone add-output" | "zone remove-output") => {
                "音频输出 ID；省略后选择"
            }
            "device_id" | "device_ids" => "音频输出 ID，使用 output list 查看",
            "milliseconds" => "延迟补偿毫秒数",
            "sample_rate" => "采样率（Hz）",
            "channels" => "通道数",
            "bit_depth" => "位深",
            "clear" => "清除自定义名称",
            "default" => "恢复系统默认音质",
            "approve" => "是否允许使用输出",
            "preference" if path == "zone set-source" => "host-local-first 主控本地优先，quality-first 音质优先",
            "preference" if path == "zone set-transport" => "raw 原文件优先，pcm 无压缩，opus 压缩传输",
            "mode" if matches!(path, "loop" | "playback loop") => "queue 队列循环，one 单曲循环，once 播放一次",
            "mode" if matches!(path, "order" | "playback order") => "sequential 顺序，shuffle 随机",
            "mode" if path.starts_with("output") => "level 电平音量，system 系统音量",
            "port" => "监听端口（auto 或 1—65535）",
            "level" => "日志等级：off、error、warn、info、debug、trace",
            "policy" => "默认更新策略",
            "kind" if path.starts_with("setup") => "初始化权限类别",
            "kind" => "来源类别",
            "allowed" => "是否允许该权限",
            "accepted_license_version" => "明确接受条款中显示的版本",
            "cursor" => "使用上页返回的继续位置，保持原筛选条件",
            "limit" => "每页最多条目数",
            "offset" => "跳过的匹配记录数",
            "path" if path == "commands" => "命令路径，例如 library scan",
            "path" => "目录路径",
            "resource" => "音源名称或 ID",
            "from" if path == "resource list" || path.ends_with("play") => "共享音源的设备 ID",
            "address" if path == "resource add" => "音频文件路径或网络地址",
            "off" if path == "resource share" => "停止分享",
            "file" if path == "playlist import" => "待导入的歌单文件路径",
            "directory" => "导出目录",
            "description" => "歌单简介",
            "note" => "个人备注",
            "draft_id" => "导入预览返回的草稿 ID",
            "shared" => "是否共享",
            "file" => "本机音频文件路径",
            "pcm" => "从标准输入读取交错 Float32 小端 PCM",
            "behavior" => "overlay：叠加；replace：替换背景",
            "background_percent" => "叠加时的背景音量百分比（0—100）",
            "latency_limit" => "音源到输出的延迟上限，填毫秒数或 auto",
            "id" if path.starts_with("playback") => "音频输入 ID",
            "source_id" => "已保存的来源连接 ID",
            "library_id" if path.starts_with("subscription") => "远端曲库 ID",
            "library_id" => "本地曲库 ID",
            "music_id" => "曲目 ID，使用 library search 查看",
            "collection_id" => "歌单 ID，使用 playback collections 查看",
            "queue_id"
                if matches!(
                    path,
                    "queue rename" | "queue delete" | "queue reorder" | "queue copy" | "queue save"
                ) =>
            {
                "队列 ID；省略后选择"
            }
            "queue_id" => "队列 ID，可用 queue list --details 查看",
            "entry_id" => "条目 ID，可区分队列或歌单中的重复曲目",
            "include_children" => "包含子曲库",
            "position_ms" => "播放位置（毫秒）",
            "percent" => "音量百分比（0—100）",
            "before" => "移到此条目前面",
            "after" => "移到此条目后面",
            "first" => "移到队首",
            "last" => "移到队尾",
            "before_queue_id" => "移到此队列前面，省略则移到末尾",
            "keep_queue_id" => "要保留的队列，默认使用选中队列",
            "next" => "在当前曲目之后插入",
            "musiclist_id" if path == "playlist favorite" => "对方的歌单 ID，使用 playlist remote 查看",
            "musiclist_id" if path.starts_with("playlist ") => "本机歌单 ID，使用 playlist list 查看",
            "musiclist_id" => "本地订阅歌单 ID",
            "endpoint_id" | "via" => "对端设备 ID",
            "attempt_id" => "登录请求 ID",
            "parent_id" | "parent" => "父曲库 ID",
            "url" => "来源服务地址",
            "username" => "来源服务用户名",
            "password_stdin" => "从标准输入读取密码直到 EOF",
            "password_file" => "读取 UTF-8 密码文件，移除末尾一个换行",
            "webdav_path" => "WebDAV 目录范围",
            "music_folder_id" => "Navidrome 音乐文件夹 ID",
            "navidrome_all" => "导入全部 Navidrome 音乐文件夹",
            "watch" | "auto_watch" => "监听后续文件变化",
            "auto_update" => "自动更新来源资料",
            "keyword" => "标题或艺术家关键词",
            "activity_id" => "扫描返回的活动 ID",
            "operation_id" => "操作返回的 ID",
            "timeout" => "最长等待秒数",
            "choice" => "对剩余差异的处理选择",
            "revision" | "view_revision" => "当前差异版本",
            "request_id" => "请求 ID",
            "session_id" => "配对会话 ID",
            "address" => "设备连接地址",
            "role" => "访问角色",
            "relation" => "设备关系",
            "permissions_bits" => "授予的权限名称，多个用逗号分隔，例如 audio-source-read",
            "message" => "附带说明",
            "page" => "管理页面",
            "root" => "只显示根曲库",
            "ids" => "指定曲库 ID",
            "basic_mode" => "使用基础扫描模式",
            _ => "参数值",
        };
        command = command.mut_arg(id, |arg| {
            arg.help(description)
                .long_help(description)
                .help_heading(if positional { "参数" } else { "选项" })
        });
    }
    for child in command.get_subcommands_mut() {
        let child_path = if path.is_empty() {
            child.get_name().to_owned()
        } else {
            format!("{path} {}", child.get_name())
        };
        *child = chinese(child.clone(), &child_path);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_locale_resolves_profile_before_help_and_keeps_json_contract() {
        use clap::FromArgMatches;
        let profile = tempfile::tempdir().unwrap();
        super::super::preferences::save(profile.path(), Locale::Chinese).unwrap();
        let path = profile.path().to_str().unwrap();
        for args in [
            vec!["ctl", "--data-dir", path, "--help"],
            vec!["ctl", "library", "list", "--data-dir", path, "--help"],
            vec!["ctl", "--help", "--data-dir", path],
        ] {
            let arguments = args.into_iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
            assert_eq!(resolve(&arguments).unwrap(), Locale::Chinese);
        }
        let args = ["ctl", "--data-dir", path, "--json", "library", "list", "--root"];
        let values: Vec<_> = [Locale::English, Locale::Chinese]
            .into_iter()
            .map(|locale| {
                let matches = command(locale).try_get_matches_from(args).unwrap();
                let cli = Cli::from_arg_matches(&matches).unwrap();
                assert!(cli.json);
                serde_json::to_value(super::super::args::to_contract(cli.group, locale, false).unwrap()).unwrap()
            })
            .collect();
        assert_eq!(values[0], values[1]);
    }

    #[test]
    fn cli_edition_help_matches_the_available_starting_points() {
        for locale in [Locale::English, Locale::Chinese] {
            let mut root = command(locale);
            let help = root.render_long_help().to_string();
            assert!(help.contains("library add") && help.contains("lianyinctl play"));
            let local = cfg!(feature = "local-preview");
            assert_eq!(help.contains("pair start"), !local, "{help}");
            let resource = command(locale)
                .try_get_matches_from(["lianyinctl", "resource", "list", "--help"])
                .unwrap_err();
            assert_eq!(resource.kind(), clap::error::ErrorKind::DisplayHelp, "{resource}");
            assert_eq!(resource.to_string().contains("--from"), !local);
            if local {
                for name in ["library", "resource", "output", "settings", "update"] {
                    let group = root.find_subcommand_mut(name).unwrap().render_long_help().to_string();
                    for term in [
                        "共享",
                        "配对",
                        "远端",
                        "订阅",
                        "sharing",
                        "paired",
                        "remote",
                        "subscription",
                        "subscribed",
                    ] {
                        assert!(!group.contains(term), "{name} still advertises {term}: {group}");
                    }
                }
                let scan = root
                    .find_subcommand_mut("library")
                    .unwrap()
                    .find_subcommand_mut("scan-wait")
                    .unwrap();
                assert!(scan.render_long_help().to_string().contains("scan-status --library-id"));
                let setup = command(locale)
                    .try_get_matches_from(["lianyinctl", "setup"])
                    .unwrap_err();
                assert!(setup.to_string().contains("terms") && !setup.to_string().contains("set-sharing"));
            }
            for (parent, name) in [
                ("", "account"),
                ("", "pair"),
                ("", "network"),
                ("", "subscription"),
                ("setup", "set-sharing"),
                ("settings", "set-sharing"),
                ("library", "set-shared"),
                ("playlist", "share"),
                ("output", "pending"),
                ("zone", "join"),
            ] {
                let group = if parent.is_empty() {
                    &root
                } else {
                    root.find_subcommand(parent).unwrap()
                };
                assert_eq!(
                    group.find_subcommand(name).is_some_and(|c| !c.is_hide_set()),
                    !local,
                    "{parent} {name}"
                );
            }
            for (parent, name) in [
                ("setup", "terms"),
                ("zone", "create"),
                ("source", "add"),
                ("playlist", "export"),
            ] {
                let group = root.find_subcommand(parent).unwrap();
                assert!(
                    group.find_subcommand(name).is_some_and(|c| !c.is_hide_set()),
                    "{parent} {name}"
                );
            }
        }
    }

    #[test]
    fn cli_locale_chinese_help_preserves_the_command_interface() {
        let help = command(Locale::Chinese).render_long_help().to_string();
        assert!(help.contains("管理曲库"), "Chinese help: {help}");
        assert!(help.contains("--data-dir"));
        assert!(help.contains("--json"));
        assert!(help.contains("setup"));
        assert!(help.contains("language"));
        let english = command(Locale::English).render_long_help().to_string();
        let summary = if cfg!(feature = "local-preview") {
            "Manage libraries and playback in the 涟音LianYin local preview"
        } else {
            "Manage Lianyin libraries, playback and sharing"
        };
        assert!(english.contains(summary));
        for locale in [Locale::English, Locale::Chinese] {
            let cli = command(locale);
            let mut volume = cli
                .find_subcommand("playback")
                .unwrap()
                .find_subcommand("volume")
                .unwrap()
                .clone();
            let volume_help = volume.render_long_help().to_string();
            assert!(volume_help.contains("--output"));
            assert!(volume_help.contains(locale.text("Output name or ID", "音频输出名称或 ID")));
            let settings = cli.find_subcommand("settings").unwrap();
            assert_eq!(
                settings.find_subcommand("capture").is_some(),
                cfg!(feature = "desktop-audio-routing")
            );
            assert!(settings.find_subcommand("set-file-behavior").is_some());
        }
    }

    #[test]
    fn cli_zone_help_explains_member_target_and_permission_replacement() {
        let root = command(Locale::Chinese);
        let zone = root.find_subcommand("zone").unwrap();
        let mut details = zone.find_subcommand("details").unwrap().clone();
        let mut capabilities = zone.find_subcommand("capabilities").unwrap().clone();
        let details_help = details.render_long_help().to_string();
        let capabilities_help = capabilities.render_long_help().to_string();
        assert!(details_help.contains("区域 ID"), "{details_help}");
        assert!(details_help.contains("zone directory"), "{details_help}");
        assert!(capabilities_help.contains("替换"), "{capabilities_help}");
    }
}
