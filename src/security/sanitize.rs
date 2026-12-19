use std::collections::HashSet;

/// Server-side HTML sanitizer for rich-text inputs originating from `@incodiy/cavator`.
/// Strips scripts, event handlers, iframes, and unsafe URL schemes while keeping
/// safe editorial formatting tags.
pub fn sanitize_html(raw_html: &str) -> String {
    let allowed_tags: HashSet<&'static str> = [
        "p",
        "br",
        "strong",
        "b",
        "em",
        "i",
        "u",
        "s",
        "blockquote",
        "code",
        "pre",
        "ul",
        "ol",
        "li",
        "h1",
        "h2",
        "h3",
        "h4",
        "a",
        "hr",
        "table",
        "thead",
        "tbody",
        "tr",
        "th",
        "td",
    ]
    .into_iter()
    .collect();

    ammonia::Builder::new()
        .tags(allowed_tags)
        .add_tag_attributes("a", &["href", "title"])
        .url_schemes(["http", "https", "mailto"].into_iter().collect())
        .link_rel(Some("noopener noreferrer"))
        .clean(raw_html)
        .to_string()
}
