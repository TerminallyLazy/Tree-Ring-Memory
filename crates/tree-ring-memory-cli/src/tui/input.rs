#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    Help,
    Rings,
    Search(String),
    Remember(String),
    Forget,
    Redact,
    Promote,
    Scar,
    Seed,
    Supersede(String),
    Consolidate,
    Export(String),
    Sync,
    Integrations,
    Evidence(String),
    Stream,
    Watch,
    Unknown(String),
}

pub fn parse_slash_command(input: &str) -> SlashCommand {
    let command = input.trim().trim_start_matches('/');
    let mut parts = command.splitn(2, char::is_whitespace);
    let name = parts.next().unwrap_or_default().to_ascii_lowercase();
    let argument = parts.next().unwrap_or_default().trim().to_string();

    match name.as_str() {
        "help" => SlashCommand::Help,
        "rings" => SlashCommand::Rings,
        "search" => SlashCommand::Search(argument),
        "remember" => SlashCommand::Remember(argument),
        "forget" => SlashCommand::Forget,
        "redact" => SlashCommand::Redact,
        "promote" => SlashCommand::Promote,
        "scar" => SlashCommand::Scar,
        "seed" => SlashCommand::Seed,
        "supersede" => SlashCommand::Supersede(argument),
        "consolidate" => SlashCommand::Consolidate,
        "export" => SlashCommand::Export(argument),
        "sync" => SlashCommand::Sync,
        "integrations" | "connect" | "doctor" => SlashCommand::Integrations,
        "evidence" | "proof" => SlashCommand::Evidence(argument),
        "stream" => SlashCommand::Stream,
        "watch" => SlashCommand::Watch,
        "" => SlashCommand::Unknown(String::new()),
        _ => SlashCommand::Unknown(name),
    }
}

pub fn command_help() -> &'static str {
    "/remember <summary>  Save a lesson\n/search <phrase>     Find current records\n/sync                Preview DOX imports\n/doctor              Inspect integration receipts\n/evidence            Read certification reports\n/rings               Expand ring statistics\n/stream  /watch      Show event or store updates\n\nReview the selected memory\n/promote  /scar  /seed   Change its ring\n/supersede <old_id>     Use it as the replacement\n/redact  /forget        Remove content or delete\n/consolidate            Group daily memories\n/export <file>          Export visible classes as JSONL"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_search_and_remember_arguments() {
        assert_eq!(
            parse_slash_command("/search stale cache"),
            SlashCommand::Search("stale cache".to_string())
        );
        assert_eq!(
            parse_slash_command("/remember User prefers concise reports"),
            SlashCommand::Remember("User prefers concise reports".to_string())
        );
    }

    #[test]
    fn parses_dangerous_commands_without_executing_them() {
        assert_eq!(parse_slash_command("/forget"), SlashCommand::Forget);
        assert_eq!(
            parse_slash_command("/supersede mem_old"),
            SlashCommand::Supersede("mem_old".to_string())
        );
    }

    #[test]
    fn parses_export_target() {
        assert_eq!(
            parse_slash_command("/export backup.jsonl"),
            SlashCommand::Export("backup.jsonl".to_string())
        );
    }

    #[test]
    fn parses_integrations_aliases() {
        assert_eq!(
            parse_slash_command("/integrations"),
            SlashCommand::Integrations
        );
        assert_eq!(parse_slash_command("/connect"), SlashCommand::Integrations);
    }

    #[test]
    fn parses_evidence_command_and_refresh_argument() {
        assert_eq!(
            parse_slash_command("/evidence"),
            SlashCommand::Evidence(String::new())
        );
        assert_eq!(
            parse_slash_command("/proof refresh"),
            SlashCommand::Evidence("refresh".to_string())
        );
    }
}
