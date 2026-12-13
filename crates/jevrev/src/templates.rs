use crate::session::Finding;

/// The review's template: its front matter, then its confirmed findings by rule, each as
/// <FILE:LINES> and the reason of its verdict.
const REVIEW: &str = r#"---
{{ model.front_matter }}
---

{% for rule in model.rules %}
{%- if not loop.first %}

{% endif -%}
### {{ rule.flags }}
{% for f in rule.findings %}
- {{ f.finding.file }}:{{ f.finding.line_range.start }}{% if f.finding.line_range.start != f.finding.line_range.end %}-{{ f.finding.line_range.end }}{% endif %}: {{ f.judgment.reason if f.judgment else "" }}
{%- endfor %}
{%- endfor %}"#;

const REVIEW_NAME: &str = "review.md";

/// The markdown templates, ready to render.
pub struct Templates {
    environment: minijinja::Environment<'static>,
}

impl Templates {
    pub fn new() -> Result<Templates, minijinja::Error> {
        let mut environment = minijinja::Environment::new();
        environment.set_syntax(
            minijinja::syntax::SyntaxConfig::builder()
                .keep_trailing_newline(true)
                .build()?,
        );
        environment.add_template(REVIEW_NAME, REVIEW)?;
        Ok(Templates { environment })
    }

    /// The review of `model`, as markdown.
    pub fn review<M: serde::Serialize>(&self, model: &M) -> Result<String, minijinja::Error> {
        self.environment
            .get_template(REVIEW_NAME)?
            .render(minijinja::context! { model => minijinja::value::Serde(model) })
    }
}

#[derive(serde::Serialize)]
pub struct ReportRule<'f> {
    pub flags: &'f str,
    pub findings: Vec<&'f Finding>,
}

#[must_use]
pub fn by_rule<'f>(findings: &[&'f Finding]) -> Vec<ReportRule<'f>> {
    let mut sorted = findings.to_vec();
    sorted.sort_by(|a, b| {
        (a.finding.file.as_str(), a.finding.line_range.start())
            .cmp(&(b.finding.file.as_str(), b.finding.line_range.start()))
    });
    let mut rules: Vec<ReportRule<'f>> = Vec::new();
    for f in sorted {
        match rules.iter_mut().find(|rule| rule.flags == f.finding.flags) {
            Some(rule) => rule.findings.push(f),
            None => rules.push(ReportRule {
                flags: &f.finding.flags,
                findings: vec![f],
            }),
        }
    }
    rules
}
