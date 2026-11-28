//! Classification of clipboard content into the categories shown in the sidebar.

/// Category of a clipboard entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Code,
    Link,
    Image,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Code => "code",
            Kind::Link => "link",
            Kind::Image => "image",
        }
    }

    pub fn parse(value: &str) -> Option<Kind> {
        match value {
            "text" => Some(Kind::Text),
            "code" => Some(Kind::Code),
            "link" => Some(Kind::Link),
            "image" => Some(Kind::Image),
            _ => None,
        }
    }

    /// Human label used in the UI ("Code · 2m ago").
    pub fn label(self) -> &'static str {
        match self {
            Kind::Text => "Text",
            Kind::Code => "Code",
            Kind::Link => "Link",
            Kind::Image => "Image",
        }
    }
}

/// Classify copied text as a link, code, or plain text.
pub fn classify_text(text: &str) -> Kind {
    let trimmed = text.trim();
    if is_link(trimmed) {
        Kind::Link
    } else if code_score(trimmed) >= 2 {
        Kind::Code
    } else {
        Kind::Text
    }
}

fn is_link(text: &str) -> bool {
    const SCHEMES: [&str; 4] = ["http://", "https://", "ftp://", "www."];
    !text.contains(char::is_whitespace)
        && SCHEMES.iter().any(|scheme| {
            text.len() > scheme.len() && text.to_ascii_lowercase().starts_with(scheme)
        })
}

/// Count independent signals that the text is source code.
fn code_score(text: &str) -> usize {
    const KEYWORDS: [&str; 18] = [
        "const ", "let ", "var ", "fn ", "pub ", "use ", "function", "def ", "class ", "import ",
        "export ", "return ", "#include", "public ", "private ", "if (", "for (", "while (",
    ];
    const SYMBOLS: [&str; 9] = ["=>", "->", "::", "();", "{}", "()", "!=", "==", "&&"];

    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let keyword_lines = lines
        .iter()
        .filter(|l| KEYWORDS.iter().any(|k| l.trim_start().starts_with(k)))
        .count();
    let code_endings = lines
        .iter()
        .filter(|l| l.trim_end().ends_with([';', '{', '}']))
        .count();
    let indented = lines
        .iter()
        .skip(1)
        .filter(|l| l.starts_with("  ") || l.starts_with('\t'))
        .count();
    let symbols = SYMBOLS.iter().filter(|s| text.contains(*s)).count();

    keyword_lines.min(2) + code_endings.min(2) + symbols.min(2) + usize::from(indented >= 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_url_is_link() {
        assert_eq!(
            classify_text("https://github.com/stargazer07/clipboard-history"),
            Kind::Link
        );
        assert_eq!(classify_text("  http://example.com/a?b=c  \n"), Kind::Link);
    }

    #[test]
    fn url_inside_sentence_is_text() {
        assert_eq!(
            classify_text("see https://example.com for details"),
            Kind::Text
        );
    }

    #[test]
    fn javascript_snippet_is_code() {
        let snippet = "const debounce = (fn, ms) => {\n  let t;\n  return (...args) => {\n    clearTimeout(t);\n  };\n};";
        assert_eq!(classify_text(snippet), Kind::Code);
    }

    #[test]
    fn single_line_statement_is_code() {
        assert_eq!(classify_text("let x = vec![1, 2, 3];"), Kind::Code);
        assert_eq!(classify_text("fn main() {}"), Kind::Code);
    }

    #[test]
    fn prose_is_text() {
        assert_eq!(
            classify_text("Quarterly report — final numbers attached"),
            Kind::Text
        );
        assert_eq!(
            classify_text("Hola, ¿cómo estás? Nos vemos mañana."),
            Kind::Text
        );
        assert_eq!(
            classify_text("map-2025-stargazer07.ClipboardHistoryPro"),
            Kind::Text
        );
    }

    #[test]
    fn kind_round_trips_through_string() {
        for kind in [Kind::Text, Kind::Code, Kind::Link, Kind::Image] {
            assert_eq!(Kind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(Kind::parse("other"), None);
    }
}
