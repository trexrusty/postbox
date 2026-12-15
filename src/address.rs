//! Email addresses as people write them: `Ada <ada@example.com>, grace@example.com`.

use std::fmt;

#[derive(Debug, PartialEq)]
pub struct Address {
    pub name: Option<String>,
    pub email: String,
}

impl Address {
    /// `None` without something on both sides of an `@`.
    pub fn parse(text: &str) -> Option<Self> {
        let (name, email) = match text.rsplit_once('<') {
            Some((name, email)) => (name, email.trim_end().strip_suffix('>')?),
            None => ("", text),
        };
        let name = name.trim();
        let unquoted = name.strip_prefix('"').and_then(|name| name.strip_suffix('"'));
        let name = unquoted.unwrap_or(name).replace("\\\"", "\"");
        let email = email.trim();
        let is_valid = email
            .split_once('@')
            .is_some_and(|(user, domain)| !user.is_empty() && !domain.is_empty() && !domain.contains('@'))
            && !email.contains(|character: char| character.is_whitespace() || "<>,;\"".contains(character));

        is_valid.then(|| Self {
            name: (!name.is_empty()).then_some(name),
            email: email.to_owned(),
        })
    }

    /// Every address in a list separated by commas, or the first part that isn't one.
    pub fn parse_list(text: &str) -> Result<Vec<Self>, String> {
        let mut is_quoted = false;
        let mut is_escaped = false;

        text.split(|character| {
            let was_escaped = is_escaped;
            is_escaped = character == '\\' && !was_escaped;
            if character == '"' && !was_escaped {
                is_quoted = !is_quoted;
            }
            !is_quoted && matches!(character, ',' | ';')
        })
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| Self::parse(part).ok_or_else(|| part.to_owned()))
        .collect()
    }
}

impl fmt::Display for Address {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        match &self.name {
            None => formatter.write_str(&self.email),
            Some(name) if name.contains(|character: char| "\",;<>@()".contains(character)) => {
                write!(formatter, "\"{}\" <{}>", name.replace('"', "\\\""), self.email)
            }
            Some(name) => write!(formatter, "{name} <{}>", self.email),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_split_outside_quotes_and_round_trip() {
        let text = r#"Ada <ada@example.com>, "Hopper, \"Grace\"" <grace@example.com>, plain@example.com"#;
        let addresses = Address::parse_list(text).unwrap();

        assert_eq!(addresses[1].name.as_deref(), Some("Hopper, \"Grace\""));
        assert_eq!(addresses[2].name, None);
        assert_eq!(
            addresses.iter().map(Address::to_string).collect::<Vec<_>>().join(", "),
            text
        );
        for wrong in [
            "ada",
            "@example.com",
            "ada@",
            "Ada <ada@example.com",
            "a da@example.com",
        ] {
            assert_eq!(Address::parse_list(wrong), Err(wrong.to_owned()));
        }
    }
}
