use corfedo_tokenizer::{
    analyze, build_code_analyzer, build_code_ident_analyzer, build_path_analyzer,
};

#[test]
fn uncased_unicode_letters_form_code_and_identifier_tokens() {
    assert_eq!(
        analyze(&mut build_code_analyzer(), "数据库_查询"),
        ["数据库", "查询"]
    );
    assert_eq!(
        analyze(&mut build_code_ident_analyzer(), "数据库_查询"),
        ["数据库_查询"]
    );
}

#[test]
fn unicode_whitespace_separates_paths() {
    assert_eq!(
        analyze(&mut build_path_analyzer(), "src\u{2003}file.rs"),
        ["src", "file", "rs"]
    );
}
