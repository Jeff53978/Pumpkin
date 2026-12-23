//! `/reportbug <description>` adds a line to `bugs.txt` in the plugin's data folder.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use pumpkin_plugin_api::{
    Context, Plugin, PluginMetadata, Server,
    command::{
        Arg, ArgumentType, Command, CommandError, CommandNode, CommandSender, ConsumedArgs,
        StringType,
    },
    commands::CommandHandler,
    common::NamedColor,
    permission,
    text::TextComponent,
};
use tracing::{info, warn};

const PLUGIN_NAME: &str = "pumpkin-reportbug";
const REPORTS_FILE: &str = "bugs.txt";
const USE_PERMISSION: &str = "pumpkin-reportbug:use";
const SECONDS_PER_DAY: i64 = 86_400;

/// `YYYY-MM-DD HH:MM UTC`.
fn format_date(seconds: i64) -> String {
    let (year, month, day) = civil_from_days(seconds.div_euclid(SECONDS_PER_DAY));
    let time = seconds.rem_euclid(SECONDS_PER_DAY);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        time / 3600,
        time % 3600 / 60
    )
}

/// Howard Hinnant's days to civil date.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

struct ReportCommand {
    file: PathBuf,
}

impl ReportCommand {
    fn save(&self, line: &str) -> std::io::Result<()> {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.file)?
            .write_all(line.as_bytes())
    }
}

impl CommandHandler for ReportCommand {
    async fn handle(
        &self,
        sender: CommandSender,
        _server: Server,
        args: ConsumedArgs,
    ) -> pumpkin_plugin_api::Result<i32, CommandError> {
        let description = match args.get_value("description") {
            Arg::Simple(text) | Arg::Msg(text) => {
                // One line per report
                text.split_whitespace().collect::<Vec<_>>().join(" ")
            }
            _ => String::new(),
        };
        if description.is_empty() {
            sender.send_error(TextComponent::text("Usage: /reportbug <description>"));
            return Ok(0);
        }
        let who = sender.as_player().map_or_else(
            || "Console".to_string(),
            |player| {
                let (x, y, z) = player.get_position();
                format!(
                    "{} @ {} {x:.0} {y:.0} {z:.0}",
                    player.get_name(),
                    player.get_world().get_name()
                )
            },
        );
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs().cast_signed());
        let line = format!("[{}] {who}: {description}\n", format_date(now));
        if let Err(error) = self.save(&line) {
            warn!(path = %self.file.display(), %error, "Could not save a bug report");
            sender.send_error(TextComponent::text("Could not save your report."));
            return Ok(0);
        }
        info!(report = line.trim_end(), "Bug reported");
        sender.send_message(
            TextComponent::text("Thanks, your bug report was saved.")
                .color_named(NamedColor::Green),
        );
        Ok(1)
    }
}

struct ReportBugPlugin;

impl Plugin for ReportBugPlugin {
    fn new() -> Self {
        Self
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: PLUGIN_NAME.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            authors: vec!["Jeff".into()],
            description: "Collects bug reports in a text file".into(),
            dependencies: vec![],
            permissions: vec![
                pumpkin_plugin_api::permissions::FS_READ_DATA.into(),
                pumpkin_plugin_api::permissions::FS_WRITE_DATA.into(),
            ],
        }
    }

    async fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
        let data_dir = PathBuf::from(context.get_data_folder());
        if let Err(error) = fs::create_dir_all(&data_dir) {
            warn!(path = %data_dir.display(), %error, "Could not create the plugin data folder");
        }
        let permission = permission::Permission {
            node: USE_PERMISSION.into(),
            description: "Report a bug".into(),
            default: permission::PermissionDefault::Op(permission::PermissionLevel::Two),
            children: vec![],
        };
        if let Err(error) = context.register_permission(&permission) {
            warn!(%error, "Could not register the permission");
        }
        let description =
            CommandNode::argument("description", &ArgumentType::String(StringType::Greedy))
                .execute(ReportCommand {
                    file: data_dir.join(REPORTS_FILE),
                });
        let command = Command::new(&["reportbug".to_string()], "Report a bug").then(description);
        context
            .register_command(command, USE_PERMISSION.to_string())
            .await;
        info!("Bug reports ready");
        Ok(())
    }

    async fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
        Ok(())
    }
}

pumpkin_plugin_api::register_plugin!(ReportBugPlugin);
