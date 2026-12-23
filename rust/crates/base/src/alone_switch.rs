//! Whether the server runs without Node (`PORTALCAST_ALONE=1`, off unless set). The rest of what that means is the
//! program's `alone` module; this one answer is below it because the catalog reads it too.

use std::sync::LazyLock;

pub fn is_on() -> bool {
    static IS_ON: LazyLock<bool> =
        LazyLock::new(|| std::env::var("PORTALCAST_ALONE").is_ok_and(|value| value == "1"));
    *IS_ON
}
