//! Which side asks the provider.

use super::*;

/// Node is told which side asks the provider, in so many words. There is no profile here, so there is no
/// provider either.
#[test]
fn one_side_asks_the_provider() {
    let ask = |front: &Front| {
        let answer = exchange(front.port, "GET /test/provider HTTP/1.1\r\n", "");
        json_body(&answer)
    };
    let said = ask(&start());
    assert_eq!(said["side"], "node");
    assert_eq!(said["took"]["status"], 404);
    assert_eq!(said["asked"]["status"], 404);
    let said = ask(&start_with(&[("PORTALCAST_PROVIDER", "rust")]));
    assert_eq!(said["side"], "rust");
    assert_eq!(said["took"]["text"], r#"{"now":"node","ok":true}"#);
    assert_eq!(said["asked"]["text"], r#"{"down":true}"#);
}
