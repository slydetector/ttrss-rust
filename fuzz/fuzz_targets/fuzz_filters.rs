//! Fuzz the article-filter engine: user-defined regex patterns compiled and
//! matched (case-insensitive, Unicode) against arbitrary title/content/link/
//! author/tag subjects, plus the match-any/inversion flags and action
//! collection (the `stop` early-return). Regex *compilation* is a Result, so
//! this targets the match/eval path — which runs on every ingested article.

#![no_main]

use libfuzzer_sys::fuzz_target;
use ttrss::core::filters::{EvalFilter, EvalRule, FilterAction, RuleType, eval_article_filters};

fuzz_target!(|q: (&str, &str, &str, &str, &str, &str, u8)| {
    let (re, title, content, link, author, tags, flags) = q;
    let filters = [
        EvalFilter {
            match_any_rule: flags & 1 != 0,
            inverse: flags & 2 != 0,
            rules: vec![
                EvalRule {
                    reg_exp: re.into(),
                    rule_type: RuleType::from_id(i32::from(flags)),
                    inverse: flags & 4 != 0,
                },
                EvalRule {
                    reg_exp: link.into(),
                    rule_type: RuleType::Both,
                    inverse: false,
                },
            ],
            actions: vec![
                FilterAction {
                    action_type: Some(author.into()),
                    param: Some(tags.into()),
                },
                FilterAction {
                    action_type: Some("stop".into()),
                    param: None,
                },
            ],
        },
        EvalFilter {
            match_any_rule: false,
            inverse: flags & 8 != 0,
            rules: vec![EvalRule {
                reg_exp: content.into(),
                rule_type: RuleType::Unknown,
                inverse: true,
            }],
            actions: vec![],
        },
    ];
    let tag_list: Vec<String> = tags.split('\x01').map(String::from).collect();
    let _ = eval_article_filters(&filters, title, content, link, author, &tag_list);
});
