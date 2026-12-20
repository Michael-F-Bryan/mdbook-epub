mod common;

use common::epub::{generate_epub, output_epub_is_valid};

#[test]
fn definition_list_is_preserved_in_epub() {
    let (mut book, _) = generate_epub("definition_list_example").unwrap();
    let chapter = book
        .get_resource_str_by_path("OEBPS/glossary.html")
        .unwrap();

    assert!(chapter.contains(concat!(
        "<dl>\n<dt>Folio</dt>\n<dd>A leaf of a book.</dd>\n",
        "<dt>Spine</dt>\n<dd>The bound edge of a book.</dd>\n</dl>"
    )));
}

#[test]
#[ignore = "CI/CD only"]
fn definition_list_epub_is_valid() {
    output_epub_is_valid("definition_list_example");
}
