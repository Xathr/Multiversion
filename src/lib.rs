//! multiversion: a Pumpkin plugin that lets other Minecraft Java versions join.
//!
//! It runs a protocol-translating proxy *inside* the server process: it listens on the public
//! port, speaks each client's own protocol version, verifies the player with Mojang, connects
//! to Pumpkin's localhost listener as a 26.3 client and hands Pumpkin the real identity through
//! Velocity-style forwarding (signed with a shared secret). Game packets flow through a chain of
//! translators between the client's version and Pumpkin's.

#![allow(non_snake_case)] // the library is named Multiversion so the plugin file is Multiversion.wasm
#![allow(clippy::too_many_lines)]

pub mod banner;
pub mod color;
pub mod config;
pub mod crypto;
pub mod i18n;
pub mod key_exchange;
pub mod net;
pub mod platform;
pub mod port_finder;
pub mod proto;
pub mod ratelimit;
pub mod report;
pub mod status;
pub mod translate;
pub mod update;

#[cfg(target_arch = "wasm32")]
pub mod auth;
#[cfg(target_arch = "wasm32")]
pub mod bedrock_log;
#[cfg(target_arch = "wasm32")]
pub mod conn;
#[cfg(target_arch = "wasm32")]
pub mod http;
#[cfg(target_arch = "wasm32")]
pub mod setup_check;
#[cfg(target_arch = "wasm32")]
pub mod updater;
#[cfg(target_arch = "wasm32")]
pub mod proxy;

#[cfg(target_arch = "wasm32")]
mod plugin {
    use crate::update::Status;
    use crate::updater::{self, Job};
    use pumpkin_plugin_api::command::{Command, CommandError, CommandNode, CommandSender, ConsumedArgs};
    use pumpkin_plugin_api::commands::CommandHandler;
    use pumpkin_plugin_api::events::{EventHandler, EventPriority, EventRef, PlayerJoinEvent};
    use pumpkin_plugin_api::permission::{Permission, PermissionDefault, PermissionLevel};
    use pumpkin_plugin_api::text::TextComponent;
    use pumpkin_plugin_api::{Context, Plugin, PluginMetadata, Server, permissions, register_plugin};
    use std::sync::Mutex;

    /// Ticks to wait after a player joins before telling them about an update.
    const JOIN_NOTICE_DELAY_TICKS: u64 = 60;
    const UPDATE_PERMISSION: &str = "multiversion:update";

    /// `/multiversion update [check|download]`.
    struct UpdateCommand(Option<Job>);
    impl CommandHandler for UpdateCommand {
        async fn handle(&self, sender: CommandSender, _server: Server, _args: ConsumedArgs) -> Result<i32, CommandError> {
            let console = sender.is_console();
            // The console gets ANSI colours (if they are on) and the plugin's tag; chat gets the
            // same colours as chat colours.
            let send = |line: &str| {
                if console {
                    sender.send_message(TextComponent::text(&format!("{} {line}", crate::color::tag("[Multiversion]"))));
                } else {
                    match TextComponent::from_json(&crate::color::chat_json(line)) {
                        Ok(component) => sender.send_message(component),
                        Err(_) => sender.send_message(TextComponent::text(&crate::color::strip(line))),
                    }
                }
            };
            // Builds a line with colours on for chat, whatever console_colors says.
            let coloured = |f: &dyn Fn() -> String| if console { f() } else { crate::color::with_colours(f) };
            // A player reads the replies in their game's language; the console in its own.
            let locale = match sender.as_player() {
                Some(player) => player.get_locale(),
                None => crate::i18n::console_language(),
            };
            let say = |key: &str| send(&coloured(&|| crate::color::dim(&crate::i18n::text(&locale, key, &[]))));
            match self.0 {
                None => {
                    let lines = if console { updater::lines(&updater::status()) } else { crate::color::with_colours(|| updater::lines_in(&locale, &updater::status())) };
                    for line in lines {
                        send(&line);
                    }
                    if console {
                        say("command.help");
                    } else if let Ok(buttons) = TextComponent::from_json(&update_buttons(&locale)) {
                        sender.send_message(buttons);
                    }
                }
                // The proxy runs the request between packets, so players never wait on the Market.
                Some(job) => {
                    if matches!(job, Job::Download) && !matches!(updater::status(), Status::Available { .. }) {
                        say("command.nothing_to_download");
                    } else if updater::request(job) {
                        say("command.asking");
                    } else {
                        say("command.busy");
                    }
                }
            }
            Ok(1)
        }
    }

    /// `/multiversion status`: who is online on which version.
    struct StatusCommand;
    impl CommandHandler for StatusCommand {
        async fn handle(&self, sender: CommandSender, _server: Server, _args: ConsumedArgs) -> Result<i32, CommandError> {
            let console = sender.is_console();
            let locale = match sender.as_player() {
                Some(player) => player.get_locale(),
                None => crate::i18n::console_language(),
            };
            let paint = |kind: &str, text: &str| match kind {
                "version" => crate::color::version(text),
                "name" => crate::color::name(text),
                _ => crate::color::dim(text),
            };
            let players = crate::status::get();
            let lines = if console { crate::status::lines(&players, &locale, &paint) } else { crate::color::with_colours(|| crate::status::lines(&players, &locale, &paint)) };
            for line in lines {
                if console {
                    sender.send_message(TextComponent::text(&format!("{} {line}", crate::color::tag("[Multiversion]"))));
                } else {
                    match TextComponent::from_json(&crate::color::chat_json(&line)) {
                        Ok(component) => sender.send_message(component),
                        Err(_) => sender.send_message(TextComponent::text(&crate::color::strip(&line))),
                    }
                }
            }
            Ok(1)
        }
    }

    /// Clickable [Check now] and [Download] for chat.
    fn update_buttons(locale: &str) -> String {
        let tr = |key: &str| crate::i18n::text(locale, key, &[]);
        let button = |label: &str, command: &str, hover: &str| {
            let click = crate::i18n::text(locale, "update.click_to_run", &[("command", command)]);
            serde_json::json!({ "text": format!("[{}]", tr(label)), "color": "aqua",
                "click_event": { "action": "run_command", "command": command },
                "hover_event": { "action": "show_text", "value": [{ "text": format!("{}\n{click}", tr(hover)), "color": "gray" }] } })
        };
        serde_json::json!({ "text": "", "extra": [
            button("update.check", "/multiversion update check", "update.check_hover"),
            { "text": " ", "color": "gray" },
            button("update.download", "/multiversion update download", "update.download_hover"),
        ]})
        .to_string()
    }

    /// Tells operators about a newer version shortly after they join.
    struct UpdateNotice;
    impl EventHandler<PlayerJoinEvent> for UpdateNotice {
        async fn handle(&self, _server: Server, event: EventRef<'_, PlayerJoinEvent>) {
            let Ok(e) = event.get() else { return };
            let may_see = e.player.has_permission(UPDATE_PERMISSION.to_string()).await || matches!(e.player.get_permission_level(), PermissionLevel::Three | PermissionLevel::Four);
            if crate::config::get().updates.notify_ops && matches!(updater::status(), Status::Available { .. }) && may_see {
                let id = e.player.get_id();
                pumpkin_plugin_api::scheduler::schedule_delayed_task(JOIN_NOTICE_DELAY_TICKS, move |server| async move {
                    let Status::Available { latest, .. } = updater::status() else { return };
                    let Some(player) = server.get_player_by_uuid(id) else { return };
                    // in the language the player's game is set to
                    let locale = player.get_locale();
                    let tr = |key: &str, values: &[(&str, &str)]| crate::i18n::text(&locale, key, values);
                    let click = tr("update.click_to_run", &[("command", "/multiversion update")]);
                    let line = serde_json::json!({ "text": "", "extra": [
                        { "text": "[Multiversion] ", "color": "blue" },
                        { "text": tr("update.out", &[("latest", &latest)]), "color": "yellow" },
                        { "text": tr("update.runs", &[("current", updater::VERSION)]), "color": "gray" },
                        { "text": tr("update.market", &[]), "color": "aqua",
                          "click_event": { "action": "open_url", "url": crate::update::PAGE_URL },
                          "hover_event": { "action": "show_text", "value": [{ "text": crate::update::PAGE_URL, "color": "gray" }] } },
                        { "text": " ", "color": "gray" },
                        { "text": tr("update.details", &[]), "color": "aqua",
                          "click_event": { "action": "run_command", "command": "/multiversion update" },
                          "hover_event": { "action": "show_text", "value": [{ "text": format!("{}\n{click}", tr("update.details_hover", &[])), "color": "gray" }] } },
                    ]})
                    .to_string();
                    if let Ok(component) = TextComponent::from_json(&line) {
                        player.send_system_message(component, false);
                    }
                });
            }
        }
    }

    pub struct MultiVersion {
        config: Mutex<Option<crate::config::Config>>,
    }

    /// Seconds until Multiversion next introduces itself to perfmon; `u32::MAX` once perfmon
    /// has answered.
    static INTRODUCE_IN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    /// Tells perfmon (if it is installed) that Multiversion answers its report, so it is watched
    /// without the admin listing it. Called every second; tried again every minute until perfmon
    /// answers: it may load later.
    async fn introduce() {
        use std::sync::atomic::Ordering::Relaxed;
        match INTRODUCE_IN.load(Relaxed) {
            u32::MAX => {}
            0 => {
                let heard = matches!(pumpkin_plugin_api::ipc::send_ipc_message("perfmon".to_string(), crate::report::hello("multiversion")).await, Ok(Ok(_)));
                INTRODUCE_IN.store(if heard { u32::MAX } else { 60 }, Relaxed);
            }
            left => INTRODUCE_IN.store(left - 1, Relaxed),
        }
    }

    impl Plugin for MultiVersion {
        fn new() -> Self {
            Self { config: Mutex::new(None) }
        }

        fn metadata(&self) -> PluginMetadata {
            PluginMetadata {
                name: "multiversion".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                authors: vec!["Xathr".into()],
                description: "Lets older and newer Minecraft Java clients join by translating their protocol.".into(),
                dependencies: vec![],
                permissions: vec![
                    permissions::NETWORK_TCP.into(),      // bind the public port, connect to Pumpkin
                    permissions::HTTP_OUTBOUND.into(),    // sessionserver.mojang.com (online mode), update check
                    permissions::FS_READ_DATA.into(),     // config.toml
                    permissions::FS_WRITE_DATA.into(),    // write default config on first start, downloaded updates
                ],
            }
        }

        /// The one message Multiversion answers: a performance monitor asking for its numbers.
        /// This can arrive while the proxy loop is waiting inside its turn, so it reads nothing
        /// the loop holds on to: the counts it reports are kept beside it (`proxy::CONNECTIONS`).
        async fn handle_ipc_message(&self, _sender: String, message: Vec<u8>) -> Result<Vec<u8>, String> {
            if !crate::report::is_ask(&message) {
                return Err("multiversion only answers {\"perfmon\":1,\"ask\":\"report\"}".into());
            }
            let memory = core::arch::wasm32::memory_size(0) as u64 * 65_536;
            let connections = crate::proxy::CONNECTIONS.load(std::sync::atomic::Ordering::Relaxed);
            Ok(crate::report::answer("multiversion", env!("CARGO_PKG_VERSION"), memory, &[("connections", connections as f64)]))
        }

        async fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
            // A panic ends the plugin for good (Pumpkin stops its driver); say what it was.
            std::panic::set_hook(Box::new(|info| crate::log::error(&format!("panic: {info}"))));
            let folder = context.get_data_folder();
            let path = format!("{folder}/config.toml");
            crate::config::set_folder(&folder);
            let config = crate::config::Config::load_or_create(&path).map_err(|e| format!("multiversion: {e}"))?;
            crate::color::set_enabled(config.console_colors);
            crate::config::set_active(config.clone());
            // Every message: the built-in languages plus whatever is in the lang folder.
            let lang_folder = format!("{folder}/lang");
            let server_language = crate::i18n::server_language(&config.language);
            // Messages an older config.toml had reworded move into the server language's file.
            let moved = crate::config::take_moved_messages();
            let moved_count = if moved.is_empty() { Ok(0) } else { crate::i18n::store_texts(&lang_folder, &server_language, &moved) };
            let (catalog, problems) = crate::i18n::load_folder(&lang_folder);
            crate::i18n::set_server_language(&config.language);
            let languages = catalog.languages().len();
            crate::i18n::install(catalog);
            crate::i18n::set_everywhere(vec![
                ("versions".into(), crate::translate::allowed_range(&config.versions)),
                ("server_version".into(), crate::proto::version::BACKEND.name()),
                ("plugin_version".into(), env!("CARGO_PKG_VERSION").into()),
            ]);
            crate::i18n::write_guide(&lang_folder);
            // Pumpkin lets a plugin write only its own data folder, so the pumpkin.toml settings
            // it needs are written out ready to paste, and checked for at runtime.
            let snippet = crate::config::pumpkin_snippet(&config);
            let _ = std::fs::write(format!("{folder}/pumpkin-settings.txt"), &snippet);
            let range = crate::translate::allowed_range(&config.versions);
            let info = crate::banner::Info {
                version: env!("CARGO_PKG_VERSION"),
                range: &range,
                listen: &config.listen.address,
                backend: &config.backend.address,
                online_mode: config.auth.online_mode,
            };
            for line in crate::banner::lines(&info) {
                crate::log::info(&line);
            }
            let language = &config.language;
            let chosen = if crate::i18n::normalise(language) == "auto" { crate::i18n::console("console.language_auto", &[]) } else { language.clone() };
            crate::log::info(&format!(
                "  {} {}",
                crate::color::dim(&crate::banner::label(&crate::i18n::console("console.languages", &[]))),
                crate::i18n::console("console.languages_detail", &[("count", &languages.to_string()), ("language", &chosen)])
            ));
            for problem in &problems {
                crate::log::warn(&crate::i18n::console("console.language_file_problem", &[("problem", problem)]));
            }
            match moved_count {
                Ok(0) => {}
                Ok(count) => crate::log::info(&crate::i18n::console("console.moved_messages", &[("count", &count.to_string()), ("file", &server_language)])),
                Err(e) => crate::log::warn(&crate::i18n::console("console.language_file_problem", &[("problem", &e)])),
            }
            let wanted = crate::i18n::server_language(language);
            if crate::i18n::normalise(language) != "auto" && !crate::i18n::has(&wanted) {
                crate::log::warn(&crate::i18n::console("console.language_missing", &[("language", language), ("file", &wanted)]));
            }
            if config.backend.forwarding_secret.is_empty() {
                crate::log::warn(&crate::i18n::console("console.secret_empty", &[]));
            }
            *self.config.lock().unwrap() = Some(config.clone());
            // Ask the Market for a newer version now, before the proxy carries any players.
            updater::set_data_folder(&folder);
            if config.updates.check {
                let mut lines = updater::run(Job::Check).await;
                if config.updates.download && matches!(updater::status(), Status::Available { downloaded: None, .. }) {
                    lines = updater::run(Job::Download).await;
                }
                for line in lines {
                    crate::log::info(&line);
                }
            }
            let _ = context.register_permission(&Permission {
                node: UPDATE_PERMISSION.into(),
                description: "Use /multiversion update".into(),
                default: PermissionDefault::Op(PermissionLevel::Three),
                children: vec![],
            });
            let command = Command::new(&["multiversion".to_string()], "Multiversion: who is on which version, and updates").then(CommandNode::literal("status").execute(StatusCommand)).then(
                CommandNode::literal("update")
                    .then(CommandNode::literal("check").execute(UpdateCommand(Some(Job::Check))))
                    .then(CommandNode::literal("download").execute(UpdateCommand(Some(Job::Download))))
                    .execute(UpdateCommand(None)),
            );
            context.register_command(command.execute(UpdateCommand(None)), "update".to_string()).await;
            context.register_event_handler::<PlayerJoinEvent, _>(UpdateNotice, EventPriority::Lowest, false);
            // Bind now; the proxy then runs a slice every server tick.
            if crate::proxy::start(config.clone()).map_err(|e| format!("multiversion: {e}"))? {
                pumpkin_plugin_api::scheduler::schedule_repeating_task(1, 1, |_server| async {
                    crate::proxy::tick().await;
                });
                pumpkin_plugin_api::scheduler::schedule_repeating_task(40, 20, |_server| async {
                    introduce().await;
                });
            } else {
                // The public port is taken, which on a first start means Pumpkin has it. Stay
                // loaded and say what to do, rather than fail with an error; first find which
                // port Pumpkin is on, so the steps name the one players use.
                if crate::port_finder::ENABLED {
                    let backend = crate::config::port_of(&config.backend.address).unwrap_or(0);
                    let config = config.clone();
                    pumpkin_plugin_api::scheduler::schedule_delayed_task(1, move |_server| async move {
                        let outcome = crate::port_finder::find(&[backend]).await;
                        let config = crate::port_finder::apply(outcome, &config);
                        for line in crate::config::setup_message(&config, &crate::config::ALL_NEEDS) {
                            crate::log::warn(&line);
                        }
                        crate::log::warn(&crate::i18n::console("console.setup_idle", &[]));
                    });
                } else {
                    for line in crate::config::setup_message(&config, &crate::config::ALL_NEEDS) {
                        crate::log::warn(&line);
                    }
                    crate::log::warn(&crate::i18n::console("console.setup_idle", &[]));
                }
            }
            // A server-list request the plugin sent to find Pumpkin's port comes back here.
            context.register_event_handler::<pumpkin_plugin_api::events::ServerListPingEvent, _>(PortCheck, EventPriority::Lowest, false);
            // Bedrock players reach Pumpkin directly; log their version and device the same way.
            context.register_event_handler::<pumpkin_plugin_api::events::PlayerJoinEvent, _>(crate::bedrock_log::JoinLog, pumpkin_plugin_api::events::EventPriority::Lowest, false);
            context.register_event_handler::<pumpkin_plugin_api::events::PlayerLeaveEvent, _>(crate::bedrock_log::LeaveLog, pumpkin_plugin_api::events::EventPriority::Lowest, false);
            Ok(())
        }

        async fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
            crate::proxy::request_stop();
            Ok(())
        }
    }

    /// Hears the plugin's own server-list requests (see `port_finder`).
    struct PortCheck;

    impl EventHandler<pumpkin_plugin_api::events::ServerListPingEvent> for PortCheck {
        async fn handle(&self, _server: Server, event: EventRef<'_, pumpkin_plugin_api::events::ServerListPingEvent>) {
            if let Ok(e) = event.get() {
                crate::port_finder::note_ping(&e.hostname);
            }
        }
    }

    register_plugin!(MultiVersion);
}

/// Logging that goes to the server console through the plugin API on wasm, stderr natively.
pub mod log {
    /// Logs a warning once per `key` for the life of the plugin.
    pub fn warn_once(key: &str, msg: &str) {
        if !crate::config::get().logging.errors {
            return;
        }
        static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if seen.iter().any(|k| k == key) {
            return;
        }
        seen.push(key.to_string());
        drop(seen);
        warn(msg);
    }
    /// Each line of a message with the plugin's tag in front, so a text of several lines
    /// reads as the plugin's on every line.
    #[cfg(target_arch = "wasm32")]
    fn tagged(msg: &str) -> String {
        let tag = crate::color::tag("[Multiversion]");
        msg.split('\n').map(|line| format!("{tag} {line}")).collect::<Vec<_>>().join("\n")
    }
    #[cfg(target_arch = "wasm32")]
    pub fn info(msg: &str) {
        pumpkin_plugin_api::logging::log(pumpkin_plugin_api::logging::LogLevel::Info, &tagged(msg));
    }
    #[cfg(target_arch = "wasm32")]
    pub fn warn(msg: &str) {
        pumpkin_plugin_api::logging::log(pumpkin_plugin_api::logging::LogLevel::Warn, &tagged(&crate::color::warn(msg)));
    }
    #[cfg(target_arch = "wasm32")]
    pub fn error(msg: &str) {
        pumpkin_plugin_api::logging::log(pumpkin_plugin_api::logging::LogLevel::Error, &tagged(&crate::color::bad(msg)));
    }
    #[cfg(target_arch = "wasm32")]
    pub fn debug(msg: &str) {
        pumpkin_plugin_api::logging::log(pumpkin_plugin_api::logging::LogLevel::Debug, &tagged(msg));
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn info(msg: &str) {
        eprintln!("[info] {msg}");
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn warn(msg: &str) {
        eprintln!("[warn] {msg}");
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn error(msg: &str) {
        eprintln!("[error] {msg}");
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn debug(msg: &str) {
        eprintln!("[debug] {msg}");
    }
}
