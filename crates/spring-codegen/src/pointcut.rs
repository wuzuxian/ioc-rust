//! Compile-time pointcut matching.
//!
//! Intentionally mirrors `spring_core::aop::pointcut_matches`; the generator
//! cannot depend on the runtime crate because generated code and the CLI are
//! versioned separately.

pub fn matches(
    pointcut: &str,
    bean: &str,
    bean_type: &str,
    interface: Option<&str>,
    method: &str,
) -> bool {
    let candidates: Vec<String> = {
        let mut candidates = vec![
            method.to_string(),
            format!("{bean}.{method}"),
            format!("{bean_type}.{method}"),
            bean.to_string(),
            bean_type.to_string(),
        ];
        if let Some(interface) = interface {
            candidates.push(format!("{interface}.{method}"));
            candidates.push(interface.to_string());
        }
        candidates
    };

    pointcut.split("||").any(|part| {
        let pattern = normalize(part);
        !pattern.is_empty()
            && candidates
                .iter()
                .any(|candidate| glob_match(&pattern, candidate))
    })
}

pub fn normalize(raw: &str) -> String {
    let raw = raw.trim();
    let raw = raw
        .strip_prefix("execution(")
        .and_then(|inner| inner.strip_suffix(')'))
        .unwrap_or(raw)
        .trim();
    let signature = raw.split('(').next().unwrap_or(raw).trim();
    let target = signature.split_whitespace().last().unwrap_or(signature);
    target
        .rsplit("..")
        .next()
        .unwrap_or(target)
        .trim()
        .to_string()
}

pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut pattern_index, mut text_index) = (0, 0);
    let mut star_index: Option<usize> = None;
    let mut star_text_index = 0;

    while text_index < text.len() {
        if pattern_index < pattern.len()
            && (pattern[pattern_index] == '?' || pattern[pattern_index] == text[text_index])
        {
            pattern_index += 1;
            text_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == '*' {
            star_index = Some(pattern_index);
            star_text_index = text_index;
            pattern_index += 1;
        } else if let Some(star) = star_index {
            pattern_index = star + 1;
            star_text_index += 1;
            text_index = star_text_index;
        } else {
            return false;
        }
    }

    while pattern_index < pattern.len() && pattern[pattern_index] == '*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_runtime_candidates() {
        assert!(matches(
            "*",
            "greetingService",
            "GreetingServiceImpl",
            Some("GreetingService"),
            "greet"
        ));
        assert!(matches(
            "execution(* GreetingService.*(..))",
            "greetingService",
            "GreetingServiceImpl",
            Some("GreetingService"),
            "greet"
        ));
        assert!(matches(
            "greetingService.greet",
            "greetingService",
            "GreetingServiceImpl",
            Some("GreetingService"),
            "greet"
        ));
        assert!(!matches(
            "OtherService.*",
            "greetingService",
            "GreetingServiceImpl",
            Some("GreetingService"),
            "greet"
        ));
    }
}
