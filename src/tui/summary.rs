//! Completion headings follow FreeHand ui.py (past_tense, find_title).
use super::*;
fn past(word: &str) -> Option<String> {
    let low = word.to_ascii_lowercase();
    let stem = low.strip_suffix("ing")?;
    if stem.len() < 2
        || !stem.bytes().all(|b| b.is_ascii_alphabetic())
        || matches!(
            low.as_str(),
            "anything"
                | "billing"
                | "ceiling"
                | "evening"
                | "everything"
                | "morning"
                | "nothing"
                | "pricing"
                | "something"
                | "spring"
                | "string"
                | "thing"
                | "things"
        )
    {
        return None;
    }
    let mut result = None;
    for prefix in ["", "re", "un", "over", "out", "mis", "under"] {
        let Some(base) = low.strip_prefix(prefix) else {
            continue;
        };
        let form = match base {
            "being" => Some("was"),
            "beginning" => Some("began"),
            "breaking" => Some("broke"),
            "bringing" => Some("brought"),
            "building" => Some("built"),
            "buying" => Some("bought"),
            "catching" => Some("caught"),
            "choosing" => Some("chose"),
            "coming" => Some("came"),
            "cutting" => Some("cut"),
            "dealing" => Some("dealt"),
            "digging" => Some("dug"),
            "doing" => Some("did"),
            "drawing" => Some("drew"),
            "feeling" => Some("felt"),
            "finding" => Some("found"),
            "getting" => Some("got"),
            "giving" => Some("gave"),
            "going" => Some("went"),
            "having" => Some("had"),
            "hitting" => Some("hit"),
            "holding" => Some("held"),
            "keeping" => Some("kept"),
            "knowing" => Some("knew"),
            "laying" => Some("laid"),
            "leading" => Some("led"),
            "leaving" => Some("left"),
            "letting" => Some("let"),
            "losing" => Some("lost"),
            "making" => Some("made"),
            "meaning" => Some("meant"),
            "meeting" => Some("met"),
            "paying" => Some("paid"),
            "putting" => Some("put"),
            "reading" => Some("read"),
            "running" => Some("ran"),
            "saying" => Some("said"),
            "seeing" => Some("saw"),
            "seeking" => Some("sought"),
            "selling" => Some("sold"),
            "sending" => Some("sent"),
            "setting" => Some("set"),
            "shooting" => Some("shot"),
            "showing" => Some("showed"),
            "sitting" => Some("sat"),
            "speaking" => Some("spoke"),
            "spending" => Some("spent"),
            "splitting" => Some("split"),
            "standing" => Some("stood"),
            "sticking" => Some("stuck"),
            "taking" => Some("took"),
            "teaching" => Some("taught"),
            "telling" => Some("told"),
            "thinking" => Some("thought"),
            "understanding" => Some("understood"),
            "winning" => Some("won"),
            "writing" => Some("wrote"),
            _ => None,
        };
        if let Some(form) = form {
            result = Some(format!("{prefix}{form}"));
            break;
        }
    }
    let mut result = result.unwrap_or_else(|| {
        if let Some(root) = stem.strip_suffix('y')
            && !root.ends_with(['a', 'e', 'i', 'o', 'u'])
        {
            format!("{root}ied")
        } else if stem.ends_with('e') {
            format!("{stem}d")
        } else {
            format!("{stem}ed")
        }
    });
    if word.starts_with(char::is_uppercase) {
        result[..1].make_ascii_uppercase();
    }
    Some(result)
}
fn completed(title: &str) -> String {
    let mut words = title.split(' ');
    let Some(mut out) = words.next().and_then(past) else {
        return title.to_owned();
    };
    let mut joined = false;
    for word in words {
        out.push(' ');
        if joined && let Some(done) = past(word) {
            out += &done;
        } else {
            out += word;
        }
        joined = matches!(word, "and" | "or");
    }
    out
}
fn bold(text: &str) -> Option<(&str, &str)> {
    text.trim_start()
        .strip_prefix("**")?
        .split_once("**")
        .filter(|(title, _)| !title.is_empty())
}
pub(super) fn live(text: &str) -> String {
    bold(text).map_or_else(String::new, |(title, _)| single(title.trim()))
}
pub(super) fn show_summary(screen: &mut Screen, ui: Ui, text: &str) {
    screen.append(&render(ui, text));
}
pub(super) fn render(ui: Ui, text: &str) -> String {
    let text = clean(text);
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let (title, body) = if let Some((title, body)) = bold(text) {
        (single(title.trim()), body)
    } else {
        let (line, body) = text.split_once('\n').unwrap_or((text, ""));
        (single(line).chars().take(100).collect::<String>(), body)
    };
    let mut out = ui.paint(Bold, &format!(" ◇ {}\n", completed(&title)));
    for line in body.trim().lines() {
        out += &ui.paint(Dim, &format!(" │  {line}\n"));
    }
    out
}
#[test]
fn summary_heading_is_anchored_and_conjugated() {
    assert_eq!(live("**Checking"), "");
    assert_eq!(live("a **word**"), "");
    assert_eq!(
        completed(&live(" **Clarifying and reading files**\nbody")),
        "Clarified and read files"
    );
    assert_eq!(completed("Pricing details"), "Pricing details");
    assert_eq!(completed("Running tests"), "Ran tests");
}
