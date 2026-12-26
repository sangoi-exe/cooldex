use super::*;

#[test]
fn attachment_preserves_admitted_kind_and_bounded_filename() {
    let value = json!({"kind":"document", "data_base64":"AQID", "filename":"file.pdf"});
    let attachment = parse_attachment(value.clone(), AttachmentKind::Document).unwrap();
    assert_eq!(attachment.filename.as_deref(), Some("file.pdf"));
    assert_eq!(attachment.decode().unwrap(), [1, 2, 3]);
    assert!(parse_attachment(value, AttachmentKind::Image).is_err());

    let value = json!({"kind":"image", "data_base64":"AQID", "filename":"é".repeat(128)});
    assert_eq!(
        parse_attachment(value, AttachmentKind::Image)
            .unwrap()
            .filename,
        None
    );
}

#[test]
fn missing_invalid_and_oversized_media_fail_without_provider_details() {
    for value in [
        Value::Null,
        json!({"kind":"private", "data_base64":"AQID"}),
        json!({"kind":"image", "data_base64":""}),
        json!({"kind":"image", "data_base64":"A".repeat(MAX_ATTACHMENT_BASE64_BYTES + 1)}),
    ] {
        let error = parse_attachment(value, AttachmentKind::Image).unwrap_err();
        assert!(!format!("{error:#}").contains("private"));
    }
}
