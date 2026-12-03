use jevrev_git::{DiffBase, DiffRange, GitDiffSpec, GitObjectId, GitRevision};

fn to_disk(base: &str) -> GitDiffSpec {
    GitDiffSpec::ToDisk {
        base: GitRevision::parse(base).unwrap(),
    }
}

fn range(base: &str, head: &str, from: DiffBase) -> GitDiffSpec {
    GitDiffSpec::Range(DiffRange {
        base: GitRevision::parse(base).unwrap(),
        head: GitRevision::parse(head).unwrap(),
        from,
    })
}

#[test]
fn diff_specs_parse_in_every_form() {
    use DiffBase::{Base, MergeBase};
    let cases = [
        ("main", to_disk("main")),
        ("a..b", range("a", "b", Base)),
        ("a...b", range("a", "b", MergeBase)),
        ("..b", range("HEAD", "b", Base)),
        ("a..", range("a", "HEAD", Base)),
        ("...b", range("HEAD", "b", MergeBase)),
        ("a...", range("a", "HEAD", MergeBase)),
        ("a..b...c", range("a..b", "c", MergeBase)),
    ];
    for (text, expected) in cases {
        assert_eq!(GitDiffSpec::parse(text).unwrap(), expected, "{text}");
        assert_eq!(
            GitDiffSpec::parse(&expected.to_string()).unwrap(),
            expected,
            "{text} as {expected}"
        );
    }
    for text in ["..", "...", "a..b..c", "a...b...c", "-x", "a b"] {
        assert_eq!(
            GitDiffSpec::parse(text).unwrap_err().to_string(),
            format!("\"{text}\" is not a diff")
        );
    }
    assert_eq!(
        GitRevision::parse("-x").unwrap_err().to_string(),
        "\"-x\" is not a revision"
    );
    assert!(GitObjectId::parse("0123456789abcdef0123456789abcdef01234567").is_ok());
    assert_eq!(
        GitObjectId::parse("ABC").unwrap_err().to_string(),
        "\"ABC\" is not an object id"
    );
}
