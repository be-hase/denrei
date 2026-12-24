//! What the Codex desktop app makes of a skill typed there, for `denrei hook`
//! (docs/spec/02-agent-adapters.md#the-agent-plugins).

/// A prompt that is exactly one Markdown link to a skill file, `[label](/…/skills/<name>/SKILL.md)`,
/// as the desktop app sends a skill. Returns the skill's name and the link's path.
pub fn skill_link(prompt: &str) -> Option<(String, String)> {
    let rest = prompt.trim().strip_prefix('[')?;
    let (label, rest) = rest.split_once("](")?;
    let target = rest.strip_suffix(')')?;
    let bad = |t: &str, extra: &[char]| t.contains(['\n', '\r']) || t.contains(extra);
    if bad(label, &['[', ']']) || bad(target, &['(', ')', '[', ']']) || !target.starts_with('/') {
        return None;
    }
    let name = target.strip_suffix("/SKILL.md")?.rsplit_once("/skills/")?.1;
    if name.is_empty() || name.contains('/') {
        return None;
    }
    // A label that names a skill (`$denrei:off`) must name this one.
    let named = label.trim().trim_start_matches('$');
    if named.contains(':') && named != format!("denrei:{name}") {
        return None;
    }
    Some((name.to_owned(), target.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_apps_skill_links() {
        let link =
            "[$denrei:on](/Users/u/.codex/plugins/cache/denrei/denrei/0.1.0/skills/on/SKILL.md)";
        assert_eq!(
            skill_link(link),
            Some((
                "on".into(),
                "/Users/u/.codex/plugins/cache/denrei/denrei/0.1.0/skills/on/SKILL.md".into()
            ))
        );
        assert!(skill_link(&format!(" {link}\n")).is_some());
        assert!(skill_link("[on](/w/skills/on/SKILL.md)").is_some());
        // Exactly one link to an absolute SKILL.md path, and nothing else.
        for not in [
            "[$denrei:status](x)",
            "see [docs](https://example.com)",
            "[Review](https://example.com/denrei/skills/on/SKILL.md)",
            "[notes] and [review](/work/plugins/denrei/skills/on/SKILL.md)",
            "[a](/x/skills/on/SKILL.md) [b](/y/skills/on/SKILL.md)",
            "[on](/w/skills/on/SKILL.md) and more",
            "[on](/w/skills//SKILL.md)",
            // A label that names another skill than the file.
            "[$denrei:off](/w/skills/on/SKILL.md)",
            "[$other:on](/w/skills/on/SKILL.md)",
        ] {
            assert_eq!(skill_link(not), None, "{not}");
        }
    }
}
