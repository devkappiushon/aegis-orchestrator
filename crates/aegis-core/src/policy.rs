//! Policy gate: rules loaded from a small line based config file.
//!
//! Each rule has a verdict (`allow`, `deny` or `ask`) and a tool name. A rule
//! can also match on the tool input with `when input contains <text>`. The
//! tool name `*` matches every tool.
//!
//! ```text
//! default allow
//! deny shell
//! ask http_post
//! deny fetch when input contains secret
//! ```
//!
//! Deny wins over ask and ask wins over allow. When no rule matches, the
//! default verdict applies. The default verdict is `allow`, so the default
//! policy is permissive.

use std::error::Error;
use std::fmt;
use std::fs;
use std::path::Path;

use crate::Decision;

/// Verdict and the reason for one tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyDecision {
    /// Verdict from the policy gate.
    pub decision: Decision,
    /// Rule or default that produced the verdict.
    pub reason: String,
}

/// One parsed policy rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// Verdict when this rule matches.
    pub decision: Decision,
    /// Tool name, or `*` for every tool.
    pub tool: String,
    /// Optional input substring that must be present.
    pub input_contains: Option<String>,
    /// Text of the rule as written in the config file.
    pub source: String,
}

impl Rule {
    fn matches(&self, tool: &str, input: &str) -> bool {
        let tool_matches = self.tool == "*" || self.tool == tool;
        if !tool_matches {
            return false;
        }
        match &self.input_contains {
            Some(pattern) => input.contains(pattern),
            None => true,
        }
    }
}

/// Policy rule set for the gate before each tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    default: Decision,
    rules: Vec<Rule>,
}

/// Errors from loading a policy config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyError {
    /// The config file could not be read.
    Io(String),
    /// A line is not a valid rule.
    Parse {
        /// One based line number.
        line: usize,
        /// What is wrong with the line.
        message: String,
    },
}

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(f, "policy config read error: {message}"),
            Self::Parse { line, message } => {
                write!(f, "policy config line {line}: {message}")
            }
        }
    }
}

impl Error for PolicyError {}

impl Policy {
    /// A policy with no rules. Every tool call is allowed.
    pub fn permissive() -> Self {
        Self {
            default: Decision::Allow,
            rules: Vec::new(),
        }
    }

    /// Load a policy from a config file.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, PolicyError> {
        let text = fs::read_to_string(path).map_err(|err| PolicyError::Io(err.to_string()))?;
        Self::parse(&text)
    }

    /// Parse a policy from config text. See the module docs for the format.
    pub fn parse(text: &str) -> Result<Self, PolicyError> {
        let mut policy = Self::permissive();
        for (index, raw_line) in text.lines().enumerate() {
            let line_number = index + 1;
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let tokens: Vec<&str> = line.split_whitespace().collect();
            if tokens[0] == "default" {
                if tokens.len() != 2 {
                    return Err(PolicyError::Parse {
                        line: line_number,
                        message: "default takes one verdict".into(),
                    });
                }
                policy.default = parse_verdict(tokens[1]).ok_or_else(|| PolicyError::Parse {
                    line: line_number,
                    message: format!("unknown verdict `{}`", tokens[1]),
                })?;
                continue;
            }
            let verdict = parse_verdict(tokens[0]).ok_or_else(|| PolicyError::Parse {
                line: line_number,
                message: format!("unknown verdict `{}`", tokens[0]),
            })?;
            if tokens.len() < 2 {
                return Err(PolicyError::Parse {
                    line: line_number,
                    message: "a rule needs a tool name".into(),
                });
            }
            let tool = tokens[1].to_string();
            let input_contains = if tokens.len() == 2 {
                None
            } else {
                let rest = line[tokens[0].len()..].trim_start();
                let rest = rest[tool.len()..].trim_start();
                let pattern = rest
                    .strip_prefix("when input contains ")
                    .ok_or_else(|| PolicyError::Parse {
                        line: line_number,
                        message: "expected `when input contains <text>`".into(),
                    })?
                    .trim();
                if pattern.is_empty() {
                    return Err(PolicyError::Parse {
                        line: line_number,
                        message: "input pattern is empty".into(),
                    });
                }
                Some(pattern.to_string())
            };
            policy.rules.push(Rule {
                decision: verdict,
                tool,
                input_contains,
                source: line.to_string(),
            });
        }
        Ok(policy)
    }

    /// Default verdict for calls that match no rule.
    pub fn default_decision(&self) -> Decision {
        self.default
    }

    /// Rules in the order they were loaded.
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// Decide one tool call. `input` is the text form of the tool input.
    pub fn evaluate(&self, tool: &str, input: &str) -> PolicyDecision {
        let mut best: Option<&Rule> = None;
        for rule in self.rules.iter().filter(|rule| rule.matches(tool, input)) {
            let replace = match best {
                None => true,
                Some(current) => severity(rule.decision) > severity(current.decision),
            };
            if replace {
                best = Some(rule);
            }
        }
        match best {
            Some(rule) => PolicyDecision {
                decision: rule.decision,
                reason: format!("matched policy rule `{}`", rule.source),
            },
            None => PolicyDecision {
                decision: self.default,
                reason: format!("default {}", decision_text(self.default)),
            },
        }
    }
}

impl Default for Policy {
    fn default() -> Self {
        Self::permissive()
    }
}

fn parse_verdict(token: &str) -> Option<Decision> {
    match token.to_ascii_lowercase().as_str() {
        "allow" => Some(Decision::Allow),
        "deny" => Some(Decision::Deny),
        "ask" => Some(Decision::Ask),
        _ => None,
    }
}

fn decision_text(decision: Decision) -> &'static str {
    match decision {
        Decision::Allow => "allow",
        Decision::Deny => "deny",
        Decision::Ask => "ask",
    }
}

fn severity(decision: Decision) -> u8 {
    match decision {
        Decision::Allow => 0,
        Decision::Ask => 1,
        Decision::Deny => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_is_permissive() {
        let policy = Policy::default();
        let verdict = policy.evaluate("shell", "rm -rf /");
        assert_eq!(verdict.decision, Decision::Allow);
        assert_eq!(verdict.reason, "default allow");
    }

    #[test]
    fn loads_rules_from_line_format() {
        let policy = Policy::parse(
            "# comment\n\
             default ask\n\
             allow read_file\n\
             deny shell\n\
             deny fetch when input contains secret key\n",
        )
        .unwrap();
        assert_eq!(policy.default_decision(), Decision::Ask);
        assert_eq!(policy.rules().len(), 3);
        assert_eq!(
            policy.evaluate("read_file", "a.txt").decision,
            Decision::Allow
        );
        assert_eq!(policy.evaluate("shell", "ls").decision, Decision::Deny);
        assert_eq!(policy.evaluate("other", "x").decision, Decision::Ask);
    }

    #[test]
    fn deny_rule_wins_over_allow_and_ask() {
        let policy = Policy::parse("allow shell\nask shell\ndeny shell\n").unwrap();
        let verdict = policy.evaluate("shell", "");
        assert_eq!(verdict.decision, Decision::Deny);
        assert!(verdict.reason.contains("deny shell"));
    }

    #[test]
    fn ask_rule_wins_over_allow() {
        let policy = Policy::parse("allow http_post\nask http_post\n").unwrap();
        assert_eq!(policy.evaluate("http_post", "").decision, Decision::Ask);
    }

    #[test]
    fn input_condition_denies_matching_argument() {
        let policy = Policy::parse("allow add\ndeny add when input contains 13\n").unwrap();
        assert_eq!(policy.evaluate("add", "2 3").decision, Decision::Allow);
        let verdict = policy.evaluate("add", "13 2");
        assert_eq!(verdict.decision, Decision::Deny);
        assert!(verdict.reason.contains("input contains 13"));
    }

    #[test]
    fn wildcard_tool_matches_every_tool() {
        let policy = Policy::parse("deny * when input contains token\n").unwrap();
        assert_eq!(
            policy.evaluate("read_file", "token=abc").decision,
            Decision::Deny
        );
        assert_eq!(policy.evaluate("read_file", "ok").decision, Decision::Allow);
    }

    #[test]
    fn rejects_bad_rule_lines() {
        assert!(matches!(
            Policy::parse("maybe shell\n"),
            Err(PolicyError::Parse { line: 1, .. })
        ));
        assert!(matches!(
            Policy::parse("deny\n"),
            Err(PolicyError::Parse { line: 1, .. })
        ));
        assert!(matches!(
            Policy::parse("deny shell unless input is x\n"),
            Err(PolicyError::Parse { line: 1, .. })
        ));
        assert!(matches!(
            Policy::parse("default allow now\n"),
            Err(PolicyError::Parse { line: 1, .. })
        ));
    }

    #[test]
    fn default_config_file_is_permissive() {
        let text = include_str!("../../../config/policy.conf");
        let policy = Policy::parse(text).unwrap();
        assert_eq!(policy.default_decision(), Decision::Allow);
        assert_eq!(
            policy.evaluate("any_tool", "any input").decision,
            Decision::Allow
        );
    }

    #[test]
    fn loads_policy_from_file() {
        let path =
            std::env::temp_dir().join(format!("aegis-policy-test-{}.conf", std::process::id()));
        fs::write(&path, "deny shell\n").unwrap();
        let policy = Policy::from_file(&path).unwrap();
        let _ = fs::remove_file(&path);
        assert_eq!(policy.evaluate("shell", "").decision, Decision::Deny);
    }
}
