mod common;

use std::path::Path;

use jevrev::output::{findings_listing, review_json, review_markdown};
use jevrev::templates::Templates;

fn fixtures() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn read(path: &Path) -> String {
    String::from_utf8(std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn review_outputs_equal_the_captured_ones() {
    let directory = fixtures().join("review");
    let templates = Templates::new().unwrap();
    for name in [
        "github-diff",
        "github-pr",
        "github-rev",
        "local-dir",
        "local-git-diff",
        "local-git-diff-to-disk",
        "local-git-rev",
        "pending",
    ] {
        let review = common::fixture(&directory.join(format!("{name}.json")));
        let expected = |label: &str| read(&directory.join(format!("{name}.{label}")));
        assert_eq!(review_json(&review) + "\n", expected("show-json"), "{name}");
        assert_eq!(
            review_markdown(&templates, &review, &review.confirmed()).unwrap() + "\n",
            expected("show-md"),
            "{name}"
        );
    }
}

#[test]
fn the_findings_listing_equals_the_captured_one() {
    let directory = fixtures().join("output");
    let findings =
        common::numbered(serde_json::from_str(&read(&directory.join("findings.json"))).unwrap());
    let listing = findings_listing(&findings);
    assert_eq!(listing, read(&directory.join("findings-colour.txt")));
    assert_eq!(
        anstream::adapter::strip_str(&listing).to_string(),
        read(&directory.join("findings-plain.txt"))
    );
}
