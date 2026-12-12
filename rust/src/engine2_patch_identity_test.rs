use super::*;

#[test]
fn patch_keeps_canonical_children_when_only_parent_has_id() {
    let mut ast = parse("A *bold* word.\n", false).expect("parse fixture");
    ast["children"][0]["id"] = json!("paragraph-id");
    let result = apply_patch(
        &ast,
        &[json!({"op":"remove", "path":"/children/0/children/1"})],
    )
    .expect("patch fixture");
    assert_eq!(result["source"], "A  word.\n");
    assert_eq!(result["ast"]["children"][0]["id"], "paragraph-id");
    let children = result["ast"]["children"][0]["children"]
        .as_array()
        .expect("canonical children");
    assert_eq!(children.len(), 1);
    assert_eq!(children[0]["value"], "A  word.");
}
