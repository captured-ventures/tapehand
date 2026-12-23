//! The conformance corpus (spec §8): every case renders twice bit-identically and matches
//! `corpus/expected` (hashes on the reference platform only; see the crate docs).
//! `TAPEHAND_CORPUS_BLESS=1` rewrites the expected metrics instead.

#[test]
fn corpus_v1_conforms() {
    let corpus = tapehand_corpus::corpus_dir();
    let scratch = std::env::temp_dir().join(format!("tapeh-corpus-test-{}", std::process::id()));
    let bless = std::env::var_os("TAPEHAND_CORPUS_BLESS").is_some();
    let res = tapehand_corpus::check(&corpus.join("projects"), &corpus.join("expected"), &scratch, bless, None);
    let _ = std::fs::remove_dir_all(&scratch);
    let problems = res.unwrap_or_else(|e| panic!("{e}"));
    assert!(problems.is_empty(), "corpus on {} ({} hashes):\n{}", tapehand_corpus::platform(),
        if tapehand_corpus::is_reference_platform() { "checking" } else { "not checking" }, problems.join("\n"));
    let cases = tapehand_corpus::cases(&corpus.join("projects")).unwrap();
    assert!(cases.len() >= 9, "{cases:?}");
}
