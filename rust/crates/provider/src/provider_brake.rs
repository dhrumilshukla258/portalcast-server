//! The brake on signing in to a portal (src/providers/signInBrake.ts): after a failed sign-in no new one
//! starts for a while, whoever needs it. A portal that refuses the account would otherwise be asked for
//! one session after the other, which is how an account gets locked for good.
//!
//! Refusals (401, 403, no token in a proper answer) wait 30 s, twice as long each time, up to 30 min; a
//! blocked account the longest at once. A portal that is away (no connection, 5xx, a maintenance page)
//! waits 30 s, 1 min, then 2 min at most: nobody is to be kept out long after it is back. A success ends
//! it, and an admin's action. It holds over a restart (`Kept`): a server that starts again and again must
//! not sign in each time.

#![allow(dead_code)] // wired by the lead

use crate::provider_standing::REFUSALS;
use crate::provider_wire::Trouble;

const FIRST_MS: u64 = 30_000;
const LONGEST_MS: u64 = 30 * 60_000;
const LONGEST_AWAY_MS: u64 = 2 * 60_000;

/// Why a sign-in failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The portal does not want this account.
    Refused,
    Blocked,
    /// It could not be asked: that says nothing about the account, nor about the session.
    Away,
}

/// A brake as it is kept over a restart: `until` is the wall clock's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    pub refusals: u32,
    pub absences: u32,
    pub until: u64,
    pub is_away: bool,
    pub is_blocked: bool,
}

/// Longer than any wait there is: the clock on the wall was set.
const NO_WAIT_MS: u64 = 25 * 3600 * 1000;

/// Times are the clock's (provider_pace.rs), which never goes back.
#[derive(Clone, Default)]
pub struct Brake {
    refusals: u32,
    absences: u32,
    until: u64,
    is_away: bool,
    is_blocked: bool,
}

impl Brake {
    pub fn kept(&self, now: u64, wall: u64) -> Kept {
        let left = self.until.saturating_sub(now);
        Kept {
            refusals: self.refusals,
            absences: self.absences,
            until: if left == 0 { 0 } else { wall + left },
            is_away: self.is_away,
            is_blocked: self.is_blocked,
        }
    }

    /// For Admin's overview: for how long nobody signs in, and why. None: whoever needs to may.
    pub fn left(&self, now: u64) -> Option<(u64, &'static str)> {
        let left = self.until.saturating_sub(now);
        let why = match (self.is_away, self.is_blocked) {
            (true, _) => "away",
            (_, true) => "blocked",
            _ => "refused",
        };
        (left > 0).then_some((left, why))
    }

    /// For the owner's notices, whether it is waited out just now or not: the account is not taken, as often as is
    /// no accident.
    pub fn refused(&self) -> Option<&'static str> {
        if self.is_blocked {
            return Some("blocked");
        }
        (self.refusals >= REFUSALS).then_some("refused")
    }

    pub fn from_kept(kept: Kept, now: u64, wall: u64) -> Brake {
        let left = kept.until.saturating_sub(wall);
        let left = if left > NO_WAIT_MS { 0 } else { left };
        Brake {
            refusals: kept.refusals,
            absences: kept.absences,
            until: if left == 0 { 0 } else { now + left },
            is_away: kept.is_away,
            is_blocked: kept.is_blocked,
        }
    }

    /// Err while no sign-in may start.
    pub fn check(&self, now: u64) -> Result<(), Trouble> {
        if self.until > now {
            let is_down = self.is_away;
            return Err(Trouble::Paused { is_down });
        }
        Ok(())
    }

    /// A sign-in failed; gives the wait. `at_least`: the portal asked for a longer one.
    pub fn failed(&mut self, failure: Failure, at_least: u64, now: u64) -> u64 {
        let doubled = |count: u32| FIRST_MS << count.min(10);
        let wait = match failure {
            Failure::Away => {
                self.absences += 1;
                doubled(self.absences - 1).min(LONGEST_AWAY_MS)
            }
            Failure::Refused | Failure::Blocked => {
                self.absences = 0;
                self.refusals += 1;
                match failure {
                    Failure::Blocked => LONGEST_MS,
                    _ => doubled(self.refusals - 1).min(LONGEST_MS),
                }
            }
        };
        let wait = wait.max(at_least);
        self.until = now + wait;
        self.is_away = failure == Failure::Away;
        self.is_blocked = failure == Failure::Blocked;
        wait
    }

    pub fn reset(&mut self) {
        *self = Brake::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_double_and_absences_stay_short() {
        let mut brake = Brake::default();
        assert!(brake.check(0).is_ok());
        let waits = [0; 5].map(|_| brake.failed(Failure::Away, 0, 0));
        assert_eq!(waits, [30_000, 60_000, 120_000, 120_000, 120_000]);
        assert_eq!(brake.check(119_999), Err(Trouble::Paused { is_down: true }));
        // An hour away does not count for the first refusal after it.
        let waits = [0; 8].map(|_| brake.failed(Failure::Refused, 0, 0) / 1000);
        assert_eq!(waits, [30, 60, 120, 240, 480, 960, 1800, 1800]);
        brake.reset();
        assert_eq!(brake.failed(Failure::Blocked, 0, 5), LONGEST_MS);
        assert_eq!(brake.left(5), Some((LONGEST_MS, "blocked")));
        assert_eq!(brake.left(5 + LONGEST_MS), None);
        assert!(brake.check(5 + LONGEST_MS).is_ok());
        assert_eq!(brake.failed(Failure::Away, 400_000, 0), 400_000);
    }

    /// For the owner: known also between two tries, and until the account is taken again.
    #[test]
    fn an_account_that_is_not_taken_is_known() {
        let mut brake = Brake::default();
        for _ in 0..5 {
            brake.failed(Failure::Away, 0, 0);
        }
        assert_eq!(brake.refused(), None, "away is no refusal");
        for want in [None, None, Some("refused")] {
            brake.failed(Failure::Refused, 0, 0);
            assert_eq!(brake.refused(), want);
        }
        brake.failed(Failure::Away, 0, 0);
        assert_eq!(brake.refused(), Some("refused"));
        brake.failed(Failure::Blocked, 0, 0);
        assert_eq!(brake.refused(), Some("blocked"));
        brake.reset();
        assert_eq!(brake.refused(), None);
    }

    #[test]
    fn it_goes_on_after_a_restart() {
        let mut brake = Brake::default();
        brake.failed(Failure::Refused, 0, 1000);
        brake.failed(Failure::Refused, 0, 1000);
        // Ten seconds later, in a process whose clock begins elsewhere.
        let kept = brake.kept(11_000, 5_000_000);
        let mut brake = Brake::from_kept(kept, 7, 5_000_000);
        assert!(brake.check(7 + 49_999).is_err());
        assert!(brake.check(7 + 50_000).is_ok());
        assert_eq!(brake.failed(Failure::Refused, 0, 0), 120_000);
        // The clock on the wall was set back by days.
        let far = Kept {
            until: 5_000_000 + 2 * NO_WAIT_MS,
            ..kept
        };
        assert!(Brake::from_kept(far, 7, 5_000_000).check(7).is_ok());
        assert_eq!(Brake::default().kept(5, 9), Kept::default());
    }
}
