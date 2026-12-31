//! Renders a request as Telegram HTML and enforces the length limit.

use crate::error::AppError;
use crate::models::{MessageFormat, SendMessageRequest};

pub const MAX_CHARS: usize = 4096;
const SEPARATOR: &str = "\n\n";

pub fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            other => escaped.push(other),
        }
    }
    escaped
}

pub fn render(request: &SendMessageRequest) -> Result<String, AppError> {
    if request.text.trim().is_empty() {
        return Err(AppError::InvalidRequest("text is empty".into()));
    }
    let present = |part: &Option<String>| part.clone().filter(|part| !part.is_empty());
    let title = present(&request.title);
    let header = present(&request.header);
    let footer = present(&request.footer);
    let format = request.format.unwrap_or_default();

    let text = match format {
        MessageFormat::Plain => escape(&request.text),
        MessageFormat::Html => request.text.clone(),
    };
    let rendered = join([
        title
            .as_deref()
            .map(|title| format!("<b>{}</b>", escape(title))),
        header.as_deref().map(escape),
        Some(text),
        footer.as_deref().map(escape),
    ]);

    // Telegram counts characters after parsing. Plain text is measured that
    // way; HTML is measured with its markup, which can only be stricter.
    let length = match format {
        MessageFormat::Plain => join([title, header, Some(request.text.clone()), footer])
            .chars()
            .count(),
        MessageFormat::Html => rendered.chars().count(),
    };
    if length > MAX_CHARS {
        return Err(AppError::InvalidRequest(format!(
            "message has {length} characters; the limit is {MAX_CHARS}"
        )));
    }
    Ok(rendered)
}

fn join(parts: [Option<String>; 4]) -> String {
    let present: Vec<String> = parts.into_iter().flatten().collect();
    present.join(SEPARATOR)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::MessageFormat;

    fn text(text: impl Into<String>) -> SendMessageRequest {
        SendMessageRequest {
            text: text.into(),
            ..Default::default()
        }
    }

    fn all_parts(format: MessageFormat) -> SendMessageRequest {
        SendMessageRequest {
            title: Some("T & <t>".into()),
            header: Some("H & <h>".into()),
            text: "<i>B</i> &amp; b".into(),
            footer: Some("F & <f>".into()),
            format: Some(format),
            ..Default::default()
        }
    }

    #[test]
    fn plain_escapes_every_part() {
        assert_eq!(
            render(&all_parts(MessageFormat::Plain)).unwrap(),
            "<b>T &amp; &lt;t&gt;</b>\n\nH &amp; &lt;h&gt;\n\n\
             &lt;i&gt;B&lt;/i&gt; &amp;amp; b\n\nF &amp; &lt;f&gt;"
        );
    }

    #[test]
    fn html_passes_only_text_through() {
        assert_eq!(
            render(&all_parts(MessageFormat::Html)).unwrap(),
            "<b>T &amp; &lt;t&gt;</b>\n\nH &amp; &lt;h&gt;\n\n\
             <i>B</i> &amp; b\n\nF &amp; &lt;f&gt;"
        );
    }

    #[test]
    fn plain_is_the_default_and_absent_parts_leave_no_gap() {
        assert_eq!(render(&text("a < b")).unwrap(), "a &lt; b");
        let request = SendMessageRequest {
            title: Some(String::new()),
            footer: Some("end".into()),
            ..text("body")
        };
        assert_eq!(render(&request).unwrap(), "body\n\nend");
    }

    #[test]
    fn empty_text_is_rejected_even_with_a_title() {
        for body in ["", " \n\t"] {
            let request = SendMessageRequest {
                title: Some("Title".into()),
                ..text(body)
            };
            let error = render(&request).unwrap_err();
            assert!(matches!(error, AppError::InvalidRequest(_)), "{error:?}");
        }
    }

    #[test]
    fn limit_is_4096_characters_not_bytes() {
        assert!(render(&text("ệ".repeat(4096))).is_ok());
        let error = render(&text("ệ".repeat(4097))).unwrap_err();
        assert!(matches!(error, AppError::InvalidRequest(_)), "{error:?}");
    }

    #[test]
    fn plain_limit_counts_all_parts_before_escaping() {
        // Escaping grows this text to 20480 characters, but Telegram shows 4096.
        assert!(render(&text("&".repeat(4096))).is_ok());

        let with_title = |length| SendMessageRequest {
            title: Some("12345678".into()),
            ..text("x".repeat(length))
        };
        // 8 for the title and 2 for the blank line leave 4086.
        assert!(render(&with_title(4086)).is_ok());
        assert!(render(&with_title(4087)).is_err());
    }

    #[test]
    fn html_limit_includes_markup() {
        let bold = |length: usize| SendMessageRequest {
            format: Some(MessageFormat::Html),
            ..text(format!("<b>{}</b>", "x".repeat(length)))
        };
        assert!(render(&bold(4089)).is_ok());
        assert!(render(&bold(4090)).is_err());
    }
}
