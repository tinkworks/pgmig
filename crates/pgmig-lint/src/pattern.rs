//! Name patterns for the `naming/*` rules.
//!
//! A pattern is a glob matched against the whole name, case-sensitive:
//!
//! - `*` matches any run of characters (possibly empty);
//! - `?` matches one character;
//! - `[...]` matches one character in the set: ranges such as `a-z` are allowed, and a leading
//!   `!` or `^` negates the set;
//! - `\` escapes the next character; any other character matches itself.
//!
//! This is the same `*`/`?` syntax as `--include`/`--exclude` (with character classes added), so
//! a snake_case name pattern is `[a-z][a-z0-9_]*`.

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Literal(char),
    AnyChar,
    Star,
    Class { negated: bool, ranges: Vec<(char, char)> },
}

/// Whether `pattern` matches all of `name`.
pub(crate) fn matches(pattern: &str, name: &str) -> bool {
    let tokens = parse(pattern);
    let chars: Vec<char> = name.chars().collect();
    match_tokens(&tokens, &chars)
}

fn parse(pattern: &str) -> Vec<Token> {
    let mut chars = pattern.chars().peekable();
    let mut tokens = Vec::new();
    while let Some(c) = chars.next() {
        match c {
            '*' => {
                if !matches!(tokens.last(), Some(Token::Star)) {
                    tokens.push(Token::Star);
                }
            }
            '?' => tokens.push(Token::AnyChar),
            '\\' => tokens.push(Token::Literal(chars.next().unwrap_or('\\'))),
            '[' => match parse_class(&mut chars) {
                Some(token) => tokens.push(token),
                None => tokens.push(Token::Literal('[')),
            },
            c => tokens.push(Token::Literal(c)),
        }
    }
    tokens
}

/// Parse a `[...]` class, leaving `chars` untouched when there is no closing `]`.
fn parse_class(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<Token> {
    let mut look = chars.clone();
    let negated = matches!(look.peek(), Some('!' | '^'));
    if negated {
        look.next();
    }
    let mut raw = Vec::new();
    loop {
        let c = look.next()?;
        if c == ']' && !raw.is_empty() {
            break;
        }
        raw.push(if c == '\\' { look.next()? } else { c });
    }
    let ranges = parse_ranges(&raw);
    *chars = look;
    Some(Token::Class { negated, ranges })
}

fn parse_ranges(raw: &[char]) -> Vec<(char, char)> {
    let mut ranges = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        if i + 2 < raw.len() && raw[i + 1] == '-' {
            ranges.push((raw[i], raw[i + 2]));
            i += 3;
        } else {
            ranges.push((raw[i], raw[i]));
            i += 1;
        }
    }
    ranges
}

fn match_tokens(tokens: &[Token], name: &[char]) -> bool {
    let (mut ti, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < name.len() {
        if ti < tokens.len() && matches!(tokens[ti], Token::Star) {
            star = Some((ti, ni));
            ti += 1;
            continue;
        }
        if ti < tokens.len() && token_matches(&tokens[ti], name[ni]) {
            ti += 1;
            ni += 1;
            continue;
        }
        match star {
            Some((sp, sn)) => {
                ti = sp + 1;
                ni = sn + 1;
                star = Some((sp, sn + 1));
            }
            None => return false,
        }
    }
    tokens[ti..].iter().all(|t| matches!(t, Token::Star))
}

fn token_matches(token: &Token, c: char) -> bool {
    match token {
        Token::Literal(want) => *want == c,
        Token::AnyChar => true,
        Token::Star => true,
        Token::Class { negated, ranges } => {
            let in_class = ranges.iter().any(|&(lo, hi)| lo <= c && c <= hi);
            in_class != *negated
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn star_and_question_mark_match_like_the_filter_globs() {
        for (pattern, name, want) in [
            ("tmp_*", "tmp_abc", true),
            ("tmp_*", "tmp_", true),
            ("tmp_*", "tmp", false),
            ("*", "any", true),
            ("a?c", "abc", true),
            ("a?c", "ac", false),
            ("*_log_*", "a_log_b_log_c", true),
            ("a*b*c", "aXbYbZc", true),
            ("Users", "Users", true),
            ("users", "Users", false),
        ] {
            assert_eq!(matches(pattern, name), want, "{pattern} vs {name}");
        }
    }

    #[test]
    fn character_classes_and_escapes_work() {
        assert!(matches("[a-z][a-z0-9_]*", "snake_case_2"));
        assert!(!matches("[a-z][a-z0-9_]*", "CamelCase"));
        assert!(!matches("[a-z][a-z0-9_]*", "2_late"));
        assert!(matches("t_[!0-9]*", "t_users"));
        assert!(!matches("t_[!0-9]*", "t_2"));
        assert!(matches("[^x]*", "table"));
        assert!(!matches("[^x]*", "x_ray"));
        assert!(matches("a\\*b", "a*b"));
        assert!(!matches("a\\*b", "axb"));
        // An unclosed class is an ordinary `[`.
        assert!(matches("[abc", "[abc"));
        assert!(!matches("[abc", "a"));
        // A literal `-` at the edges of a class.
        assert!(matches("[-a]", "-"));
        assert!(matches("[a-]", "-"));
    }
}
