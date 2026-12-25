// =============================================================================
// Classification helpers
// =============================================================================

use std::borrow::Cow;

/// Process name for matching: Windows names end in `.exe`.
pub(super) fn match_name(name: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        Cow::Borrowed(name.strip_suffix(".exe").unwrap_or(name))
    } else {
        Cow::Borrowed(name)
    }
}

/// Command line for matching: on Windows, `/` separators and no `.exe` or folder
/// on the program itself (`C:\Program Files\x\claude.exe -c` → `.../claude -c`).
pub(super) fn match_command(command: &str) -> Cow<'_, str> {
    if !cfg!(windows) {
        return Cow::Borrowed(command);
    }
    let command = command.replace('\\', "/");
    let Some(end) = command.to_ascii_lowercase().find(".exe") else {
        return Cow::Owned(command);
    };
    // `claude --flag C:/x.exe`: started by name, so the `.exe` is an argument's.
    let has_folder = command.as_bytes().get(1) == Some(&b':') || command.starts_with("//");
    if !has_folder && command[..end].contains(' ') {
        return Cow::Owned(command);
    }
    // Spaces in the program's folder would end its first token early.
    let program = command[..end].replace(' ', "_");
    Cow::Owned(program + &command[end + ".exe".len()..])
}

/// Claude Desktop on Windows: its program is also called `claude.exe`.
pub(super) fn is_windows_desktop_app(cmd: &str) -> bool {
    cfg!(windows) && (cmd.contains("/AnthropicClaude/") || cmd.contains("/WindowsApps/Claude_"))
}

/// Check if a process is the claude-view binary (not sidecar, not a directory match).
/// Requires the process name itself to be "claude-view" — pure substring matching
/// on the command line would false-positive on paths like `/backup/claude-view-old/`.
pub(super) fn is_claude_view_binary(name: &str, cmd: &str) -> bool {
    name == "claude-view" && !cmd.contains("sidecar/dist/index.js")
}

/// Check if a process named "claude" is actually from the Anthropic Claude package.
/// Validates against known installation paths and package identifiers to prevent
/// false positives from unrelated binaries that happen to be named "claude".
pub(super) fn is_anthropic_claude(cmd: &str) -> bool {
    // Empty command (SIP-restricted on macOS) — accept name-only match as fallback
    // because the sysctl resolution already ran and couldn't resolve it.
    if cmd.is_empty() {
        return false;
    }
    // High-confidence: known Anthropic package paths
    if cmd.contains("@anthropic-ai/claude")
        || cmd.contains("anthropic.claude-code")
        || cmd.contains(".claude/local")
    {
        return true;
    }
    // Medium-confidence: the first token's basename must be exactly "claude"
    // (not "claude-game", "claude-wrapper", etc.)
    let first_token = cmd.split_whitespace().next().unwrap_or("");
    let basename = first_token.rsplit('/').next().unwrap_or(first_token);
    basename == "claude"
}

/// Check if a `node` (or `env`) process is running Claude Code via npm/npx.
///
/// npm-installed Claude Code runs as `node .../cli.js` where the path
/// contains either `@anthropic-ai/claude` (npm global) or `.bin/claude` (npx symlink).
pub(super) fn is_node_running_claude(name: &str, cmd: &str) -> bool {
    if name != "node" && name != "env" {
        return false;
    }
    cmd.split_whitespace().any(|token| {
        token.contains("@anthropic-ai/claude") || token.rsplit('/').next().unwrap_or("") == "claude"
    })
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn claude_exe_is_recognized() {
        let cmd = match_command(r"C:\Program Files\Claude Code\claude.exe --resume");
        assert_eq!(match_name("claude.exe"), "claude");
        assert!(is_anthropic_claude(&cmd));
        assert!(!is_windows_desktop_app(&cmd));
        assert_eq!(
            match_command("claude --mcp C:/x.exe"),
            "claude --mcp C:/x.exe"
        );
        assert_eq!(match_command("é.exe"), "é");
    }

    #[test]
    fn claude_desktop_is_not_the_cli() {
        assert!(is_windows_desktop_app(&match_command(
            r"C:\Local\AnthropicClaude\app-1.0\claude.exe --type=gpu"
        )));
    }

    #[test]
    fn npm_install_and_helper_are_recognized() {
        let cli = match_command(
            r"C:\Program Files\nodejs\node.exe C:\npm\node_modules\@anthropic-ai\claude-code\cli.js",
        );
        assert!(is_node_running_claude(&match_name("node.exe"), &cli));
        assert!(match_command(r"node.exe sidecar\dist\index.js").contains("sidecar/dist/index.js"));
    }
}
