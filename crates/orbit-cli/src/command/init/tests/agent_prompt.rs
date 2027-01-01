//! The detected-agents block names only families Orbit ships a crew for.

use crate::command::init::agent_detect::DetectedAgents;
use crate::command::init::agent_prompt::detected_agent_lines;

#[test]
fn detected_agents_block_omits_ollama_cli() {
    let cases = [
        (
            "claude found",
            DetectedAgents {
                claude_cli: true,
                ..DetectedAgents::default()
            },
            "found",
        ),
        ("none found", DetectedAgents::default(), "not found"),
    ];
    for (label, detected, claude_status) in cases {
        let lines = detected_agent_lines(&detected);
        let expected = expected_block(claude_status);
        assert!(
            !lines.contains("Ollama"),
            "F-13 (ORB-44805): {label}: the detected-agents block must not report Ollama CLI\n{lines}"
        );
        assert_eq!(
            lines, expected,
            "F-13 (ORB-44805): {label}: the block lists only the families Orbit ships a crew for"
        );
    }
}

fn expected_block(claude_status: &str) -> String {
    [
        format!("  Claude CLI         {claude_status}"),
        "  Codex CLI          not found".to_string(),
        "  Antigravity CLI    not found".to_string(),
        "  Gemini CLI         not found".to_string(),
        "  Grok CLI           not found".to_string(),
        "  Copilot CLI        not found".to_string(),
        "  Muse Code CLI      not found".to_string(),
    ]
    .join("\n")
}
