//! What may take a title out of a list, and what may not. That the rest is as in Node: list_warm_tests.rs,
//! which replays the recorded scans too.

use super::*;
use crate::list_store::write;
use crate::list_warm::tests::{
    HOUR, START, Say, Shelf, Told, World, bad_answers, but_for, film, page_of, show,
};
use crate::provider_pace::locked;
use std::sync::atomic::Ordering;

/// Of the stored films 1, 2, 3 and 9 and the series 4 and 8, 9 and 8 are gone.
fn two_are_gone() -> Vec<Shelf> {
    vec![(
        "movies 10",
        vec![vec![film(1), film(2)], vec![show(4), film(3)]],
    )]
}

fn world() -> World {
    let world = World::new();
    world.genre(Kind::Films, "10");
    world.list(Kind::Films, "10", [1, 2, 3, 9]);
    world.list(Kind::Shows, "10", [4, 8]);
    let c = world.conn();
    for media in ["movie_1", "movie_9", "series_8"] {
        c.execute(
            "INSERT INTO user_progress (userId, profileId, mediaId, progress, createdAt, updatedAt) \
             VALUES (1, 1, ?1, 50.0, '', '')",
            [media],
        )
        .unwrap();
    }
    world
}

fn progress(world: &World) -> i64 {
    let sql = "SELECT COUNT(*) FROM user_progress WHERE progress = 50.0";
    world.conn().query_row(sql, [], |row| row.get(0)).unwrap()
}

fn answer(world: &World, shelves: Vec<Shelf>) {
    world.answer(move |_, op, args| page_of(&shelves, op, args));
}

async fn compare(world: &World) -> (Ran, Vec<String>) {
    let told = Told::default();
    let ran = catch_up(&world.ctx(), None, 0, &told).await;
    let told = locked(&told.0).clone();
    (ran, told)
}

fn both(world: &World) -> (Vec<i64>, Vec<i64>) {
    let of = |kind| world.ids(kind, "10").unwrap_or_default();
    (of(Kind::Films), of(Kind::Shows))
}

/// Whatever is wrong with whichever answer: only what is truly gone leaves, only after a whole reading, and
/// nobody's progress changes.
#[tokio::test]
async fn no_bad_answer_removes_a_title() {
    let gone = ["movie_9 of 10", "series_8 of 10"];
    for bad in bad_answers() {
        for nth in 0..4 {
            let world = world();
            let what = format!("{bad:?} to question {nth}");
            world.answer(but_for(two_are_gone(), nth, bad.clone()));
            let (_, told) = compare(&world).await;
            // Question 2 only asks whether there is more, and all four had come.
            if nth < 2 {
                let is_same = matches!(&bad, Say::Ok(text) if text == "again") && nth == 0;
                assert!(is_same || told.is_empty(), "{what}: {told:?}");
            }
            if told.is_empty() {
                assert_eq!(both(&world), (vec![1, 2, 3, 9], vec![4, 8]), "{what}");
            } else {
                assert_eq!(told, gone, "{what}");
            }
            assert_eq!(progress(&world), 3, "{what}");

            answer(&world, two_are_gone());
            compare(&world).await;
            assert_eq!(both(&world), (vec![1, 2, 3], vec![4]), "{what}");
            assert_eq!(progress(&world), 3, "{what}");
        }
    }
}

/// As many entries as the provider counts, but one of them twice: a title was missed. Node removes it.
#[tokio::test]
async fn overlapping_pages_remove_nothing() {
    let world = world();
    let pages = vec![vec![film(1), film(2)], vec![film(2), show(4), film(9)]];
    answer(&world, vec![("movies 10", pages)]);
    let (ran, told) = compare(&world).await;
    assert!(ran.ran && ran.changed.is_empty() && told.is_empty());
    assert_eq!(both(&world), (vec![1, 2, 3, 9], vec![4, 8]));

    // The provider has more than the list, and repeats itself: what is new is added.
    let pages = vec![
        vec![film(1), film(20), film(2), film(9)],
        vec![film(1), film(2), film(9)],
        vec![film(21)],
    ];
    answer(&world, vec![("movies 10", pages)]);
    let (_, told) = compare(&world).await;
    assert!(told.is_empty());
    assert_eq!(both(&world), (vec![20, 1, 2, 3, 9], vec![4, 8]));
}

#[tokio::test]
async fn a_total_that_is_none_compares_nothing() {
    for total in ["\"many\"", "-3", "null", "[]", "{}", "false", "\"\"", "0.4"] {
        let world = world();
        let page = format!(r#"{{"js":{{"total_items":{total},"data":[{{"id":"1"}}]}}}}"#);
        world.answer(move |_, _, _| Say::Ok(page.clone()));
        let (_, told) = compare(&world).await;
        assert!(told.is_empty(), "{total}");
        assert_eq!(world.questions().len(), 1, "{total}");
        assert_eq!(both(&world), (vec![1, 2, 3, 9], vec![4, 8]), "{total}");
    }
}

/// Films 1 to `count` of category 10.
fn first(count: i64) -> Vec<Shelf> {
    vec![("movies 10", vec![(1..=count).map(film).collect()])]
}

fn a_long_list(count: i64) -> World {
    let world = World::new();
    world.genre(Kind::Films, "10");
    world.list(Kind::Films, "10", 1..=count);
    world
}

/// So many films are left when the provider has only the first `count`, `hours` later.
async fn left(world: &World, hours: u64, count: i64) -> usize {
    world.now.fetch_add(hours * HOUR, Ordering::SeqCst);
    answer(world, first(count));
    compare(world).await;
    world.ids(Kind::Films, "10").unwrap().len()
}

fn is_in_doubt(world: &World) -> bool {
    config(&world.conn(), DOUBTS)
        .unwrap()
        .get("vod_streams_10")
        .is_some()
}

/// A short list that says it is whole is believed when it comes a second time, most of a day later.
#[tokio::test]
async fn much_of_a_list_goes_only_when_it_is_said_twice() {
    let world = a_long_list(200);
    assert_eq!(left(&world, 0, 10).await, 200);
    assert_eq!(left(&world, 1, 10).await, 200);
    assert!(is_in_doubt(&world));
    assert_eq!(left(&world, 23, 10).await, 10);
    assert!(!is_in_doubt(&world));

    // A few, or a small part, go at once.
    assert_eq!(left(&a_long_list(100), 0, 80).await, 80);
    assert_eq!(left(&a_long_list(100), 0, 79).await, 100);
    assert_eq!(left(&a_long_list(300), 0, 270).await, 270);
    assert_eq!(left(&a_long_list(300), 0, 269).await, 300);
    // Many do not, however long the list.
    assert_eq!(left(&a_long_list(4000), 0, 3800).await, 3800);
    let world = a_long_list(4000);
    assert_eq!(left(&world, 0, 3799).await, 4000);
    assert_eq!(left(&world, 24, 3799).await, 3799);
}

/// Two outages with something else between them, or far apart, or not alike, are no confirmation.
#[tokio::test]
async fn two_outages_do_not_add_up() {
    let world = a_long_list(200);
    assert_eq!(left(&world, 0, 10).await, 200);
    // Whole again.
    assert_eq!(left(&world, 24, 200).await, 200);
    assert!(!is_in_doubt(&world));
    assert_eq!(left(&world, 24, 10).await, 200);
    // No answer, or one that proves nothing.
    for bad in bad_answers() {
        if matches!(&bad, Say::Ok(text) if text == "again") {
            continue;
        }
        assert!(is_in_doubt(&world));
        world.now.fetch_add(24 * HOUR, Ordering::SeqCst);
        world.answer(but_for(first(10), 0, bad.clone()));
        compare(&world).await;
        assert!(!is_in_doubt(&world), "{bad:?}");
        assert_eq!(left(&world, 24, 10).await, 200, "{bad:?}");
    }
    // Too long ago.
    assert_eq!(left(&world, 73, 10).await, 200);
    // Shorter then than now: those that are missing now were missing then.
    assert_eq!(left(&world, 24, 60).await, 60);
    assert!(!is_in_doubt(&world));
}

/// Two short answers of the same length with other titles: only what both miss goes, the rest a day later.
#[tokio::test]
async fn only_what_was_missing_both_times_goes() {
    let world = a_long_list(200);
    let say = |hours: u64, ids: std::ops::RangeInclusive<i64>| {
        world.now.fetch_add(hours * HOUR, Ordering::SeqCst);
        answer(&world, vec![("movies 10", vec![ids.map(film).collect()])]);
        compare(&world)
    };
    let left = || world.ids(Kind::Films, "10").unwrap();
    assert!(say(0, 1..=100).await.1.is_empty());
    assert!(
        say(24, 101..=200).await.1.is_empty(),
        "none was missing twice"
    );
    assert_eq!(left().len(), 200);
    // Of 1 to 100, which were missing a day ago, 1 to 60 still are; 161 to 200 are for the first time.
    assert_eq!(say(24, 61..=160).await.1.len(), 60);
    assert_eq!(left(), (61..=200).collect::<Vec<i64>>());
    assert!(is_in_doubt(&world));
    assert_eq!(say(24, 61..=160).await.1.len(), 40);
    assert_eq!(left(), (61..=160).collect::<Vec<i64>>());
    assert!(!is_in_doubt(&world));
}

/// One that is back at a look in between has to be missing twice anew.
#[tokio::test]
async fn a_look_in_between_only_takes_out_of_the_doubt() {
    let world = a_long_list(200);
    assert_eq!(left(&world, 0, 10).await, 200);
    assert_eq!(left(&world, 1, 90).await, 200);
    assert_eq!(left(&world, 23, 10).await, 90);
    assert!(is_in_doubt(&world));
    assert_eq!(left(&world, 24, 10).await, 10);
}

/// However short the list: more than half of its films or of its series never go at the first look.
#[tokio::test]
async fn most_of_a_small_list_is_doubted_too() {
    let world = a_long_list(20);
    assert_eq!(left(&world, 0, 1).await, 20);
    assert_eq!(left(&world, 24, 1).await, 1);
    assert_eq!(left(&a_long_list(20), 0, 10).await, 10);
    assert_eq!(left(&a_long_list(20), 0, 9).await, 20);

    // All the films of a category whose many series are there.
    let world = World::new();
    world.genre(Kind::Films, "10");
    world.list(Kind::Films, "10", [1, 2]);
    world.list(Kind::Shows, "10", 11..=40);
    let series = || vec![("movies 10", vec![(11..=40).map(show).collect()])];
    answer(&world, series());
    compare(&world).await;
    assert_eq!(world.ids(Kind::Films, "10"), Some(vec![1, 2]));
    world.now.fetch_add(24 * HOUR, Ordering::SeqCst);
    answer(&world, series());
    compare(&world).await;
    assert_eq!(world.ids(Kind::Films, "10"), Some(vec![]));
}

/// The record as src/services/listDoubts.ts reads it, and what it takes: a tenth of the largest list that was seen.
#[test]
fn a_doubt_is_small() {
    let base = 3_i64 << 48;
    assert_eq!(steps(&[base + 9, base + 2]), [base + 2, 7]);
    let doubt = json!({ "at": 5, "films": steps(&[504, 501]), "shows": [] });
    assert_eq!(
        noted(&doubt),
        (5, [HashSet::from([501, 504]), HashSet::new()])
    );
    let ids: Vec<i64> = (1..=3266).map(|n| n * 300).collect();
    assert!(json!(steps(&ids)).to_string().len() < 14_000);
    assert_eq!(steps(&(1..=20_000).collect::<Vec<i64>>()).len(), NOTED);
}

/// The doubt ends when the titles have left, not when that begins.
#[tokio::test]
async fn a_doubt_stays_until_all_is_taken_out() {
    let world = a_long_list(200);
    assert_eq!(left(&world, 0, 10).await, 200);
    world.now.fetch_add(24 * HOUR, Ordering::SeqCst);
    catch_up(&world.ctx(), None, 0, &Fails("")).await;
    assert_eq!(world.ids(Kind::Films, "10").unwrap().len(), 200);
    assert!(is_in_doubt(&world));
    assert_eq!(left(&world, 24, 10).await, 10);
    assert!(!is_in_doubt(&world));
}

/// Not after a whole round of all categories: the next day.
#[tokio::test]
async fn the_next_sweep_looks_at_a_doubted_list_again() {
    let world = a_long_list(200);
    for id in 11..=20 {
        world.genre(Kind::Films, &id.to_string());
    }
    let day = || {
        world.now.fetch_add(24 * HOUR, Ordering::SeqCst);
        answer(&world, first(10));
    };
    let x = world.ctx();
    day();
    let swept = sweep(&x, &NobodyIsTold).await.unwrap();
    assert_eq!(swept.compared, [""; 0], "in doubt, and empty answers");
    day();
    let swept = sweep(&x, &NobodyIsTold).await.unwrap();
    assert_eq!(swept.compared, ["10"]);
    assert_eq!(world.questions().len(), 7, "five others and two pages");
    assert_eq!(world.ids(Kind::Films, "10").unwrap().len(), 10);
    day();
    sweep(&x, &NobodyIsTold).await.unwrap();
    let asked = world.questions();
    assert!(asked.contains(&"movies 20 p1".to_string()), "{asked:?}");
}

/// A list Node stored with film 3 twice: as long as the provider's, and without film 4.
#[tokio::test]
async fn a_title_stored_twice_hides_none() {
    let world = World::new();
    world.genre(Kind::Films, "10");
    world.list(Kind::Films, "10", [1, 2, 3, 3]);
    answer(&world, first(4));
    let (_, told) = compare(&world).await;
    assert!(told.is_empty());
    assert_eq!(world.ids(Kind::Films, "10"), Some(vec![4, 1, 2, 3]));
}

/// What decides whether viewers' progress ends: only what this profile's provider answered.
#[tokio::test]
async fn only_what_was_compared_is_given_on() {
    let world = World::new();
    let other = ((1u64 << 48) + 1).to_string();
    for id in ["1", "2", "3", "4", other.as_str()] {
        world.genre(Kind::Films, id);
    }
    world.answer(|_, op, args| match args["category"].as_str().unwrap() {
        "1" => page_of(&[("movies 1", vec![vec![film(1)]])], op, args),
        "2" => Say::Down,
        "3" => Say::Failed(Some(404)),
        _ => Say::Ok("{\"js\":false}".into()),
    });
    let swept = sweep(&world.ctx(), &NobodyIsTold).await.unwrap();
    assert_eq!(swept.compared, ["1"]);
    assert_eq!(swept.categories.len(), 5);
}

/// Fails for this title; "": for all.
struct Fails(&'static str);

impl Gone for Fails {
    async fn gone(&self, id: String, _category: String) -> Result<(), String> {
        if self.0.is_empty() || id == self.0 {
            return Err("the other side did not answer".into());
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_title_nobody_took_in_stays_until_the_next_turn() {
    let world = world();
    answer(&world, two_are_gone());
    catch_up(&world.ctx(), None, 0, &Fails("movie_9")).await;
    assert_eq!(both(&world), (vec![1, 2, 3, 9], vec![4]));
    catch_up(&world.ctx(), None, 0, &NobodyIsTold).await;
    assert_eq!(both(&world), (vec![1, 2, 3], vec![4]));
}

/// While the pages are read, an open takes out a title or the profile is edited.
#[tokio::test]
async fn what_changed_meanwhile_stays_changed() {
    for edit in ["open", "lists", "category", "switch"] {
        let world = std::sync::Arc::new(world());
        let shelves = two_are_gone();
        let other = std::sync::Arc::downgrade(&world);
        world.answer(move |n, op, args| {
            let world = other.upgrade().unwrap();
            let c = world.conn();
            match edit {
                _ if n != 1 => {}
                "open" => {
                    let text = r#"[{"num":1,"stream_id":1},{"num":3,"stream_id":3},{"num":4,"stream_id":9}]"#;
                    write(&c, "vod_streams_10", text, START).unwrap();
                }
                "lists" => {
                    c.execute("DELETE FROM xtream_cache", []).unwrap();
                }
                "category" => {
                    let later = "UPDATE genres SET createdAt = '2030-01-01 00:00:00.000 +00:00'";
                    c.execute(later, []).unwrap();
                }
                _ => world.slot.store(1, Ordering::SeqCst),
            }
            page_of(&shelves, op, args)
        });
        let (ran, told) = compare(&world).await;
        let want = match edit {
            "open" => (vec![1, 3], vec![4]),
            "lists" => (vec![], vec![]),
            _ => (vec![1, 2, 3, 9], vec![4, 8]),
        };
        assert_eq!(both(&world), want, "{edit}");
        let is_stopped = matches!(edit, "category" | "switch");
        assert_eq!(
            (ran.ran, told.is_empty()),
            (!is_stopped, is_stopped),
            "{edit}"
        );
    }
}

#[tokio::test]
async fn the_turn_moves_only_when_it_was_done() {
    let world = World::new();
    for id in 1..=7 {
        world.genre(Kind::Films, &id.to_string());
    }
    let cursor = || config(&world.conn(), CURSOR).unwrap();
    let x = world.ctx();
    let first = ["1", "2", "3", "4", "5"];

    for away in [Say::Down, Say::Paused] {
        world.answer(move |_, _, _| away.clone());
        assert_eq!(sweep(&x, &NobodyIsTold).await, None);
        assert_eq!((cursor(), world.questions().len()), (Value::Null, 5));
    }
    // One film in each.
    world.answer(|_, _, args| {
        let id = args["category"].as_str().unwrap().parse().unwrap();
        Say::Ok(json!({ "js": { "total_items": 1, "data": [film(id)] } }).to_string())
    });
    {
        let _other = world.turns.take("catch_up").unwrap();
        assert_eq!(sweep(&x, &NobodyIsTold).await, None);
        assert_eq!((cursor(), world.questions().len()), (Value::Null, 0));
    }
    assert_eq!(sweep(&x, &NobodyIsTold).await.unwrap().compared, first);
    assert_eq!(cursor(), json!(5));
    // A category that is refused was looked at: the next ones get their turn.
    world.answer(|n, _, _| {
        if n == 0 {
            Say::Failed(Some(403))
        } else {
            Say::Down
        }
    });
    let swept = sweep(&x, &NobodyIsTold).await.unwrap();
    assert_eq!(swept.compared, [""; 0]);
    assert_eq!((swept.categories.len(), cursor()), (7, json!(3)));
}

#[test]
fn a_category_goes_only_when_it_is_known_to_hold_nothing() {
    let world = World::new();
    for id in ["1", "2", "3", "4", "5"] {
        world.genre(Kind::Films, id);
        world.genre(Kind::Shows, id);
    }
    let c = &mut world.conn();
    // 1: never read. 2: films, series not read. 3: series, films not read. 4: neither can be read.
    world.list(Kind::Films, "2", [1]);
    world.list(Kind::Shows, "3", [2]);
    for key in ["vod_streams_4", "series_list_4"] {
        write(c, key, "[{\"cut", START).unwrap();
    }
    world.list(Kind::Films, "5", []);
    world.list(Kind::Shows, "5", []);
    assert_eq!(clean_genres(c, 0).unwrap(), 3);
    let shown = |kind: Kind| {
        let ids = ["1", "2", "3", "4", "5"].into_iter();
        ids.filter(|id| world.is_shown(kind, id))
            .collect::<String>()
    };
    assert_eq!(
        (shown(Kind::Films), shown(Kind::Shows)),
        ("124".into(), "1234".into())
    );
}
