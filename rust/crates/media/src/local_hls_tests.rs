use super::*;

fn recorded() -> Value {
    let file = portalcast_base::testing::cases().join("leftovers.json");
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

#[test]
fn halves_go_up_as_in_javascript() {
    for (x, want) in [
        (0.0625, "0.063"),
        (10.0625, "10.063"),
        (6.0, "6.000"),
        (0.1, "0.100"),
        (12.3456, "12.346"),
        (1.2344999, "1.234"),
        (0.0004, "0.000"),
        (0.0005, "0.001"),
        (-1.5, "-1.500"),
        (-0.0, "0.000"),
        (123456.7891, "123456.789"),
    ] {
        assert_eq!(to_fixed(x), want, "{x}");
    }
    assert_eq!(js_round(2.5), 3.0);
    assert_eq!(js_round(-2.5), -2.0);
    assert_eq!(js_round(0.49999999999999994), 0.0);
}

#[test]
fn keyframes_are_read_as_node_reads_them() {
    let all = recorded();
    let cases = all["remux"]["keyframes"].as_array().unwrap();
    assert!(cases.len() >= 6);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let mut times: Vec<f64> = case["stdout"]
            .as_str()
            .unwrap()
            .split('\n')
            .filter_map(keyframe_of)
            .collect();
        times.sort_by(f64::total_cmp);
        let want: Vec<f64> = match case["times"].as_array() {
            Some(times) => times.iter().map(|t| t.as_f64().unwrap()).collect(),
            None => Vec::new(),
        };
        assert_eq!(times, want, "{name}");
    }
}

#[test]
fn segments_and_playlists_are_node_s() {
    let all = recorded();
    let cases = all["remux"]["segments"].as_array().unwrap();
    assert!(cases.len() >= 8);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let keyframes: Vec<f64> = case["keyframes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t.as_f64().unwrap())
            .collect();
        let segments = segments_for(&keyframes, case["total"].as_f64().unwrap());
        let want = case["segments"].as_array().unwrap();
        assert_eq!(segments.len(), want.len(), "{name}");
        for (got, want) in segments.iter().zip(want) {
            assert_eq!(got.start, want["start"].as_f64().unwrap(), "{name}");
            assert_eq!(got.duration, want["duration"].as_f64().unwrap(), "{name}");
        }
        let token = case["token"].as_str().unwrap();
        assert_eq!(
            playlist_for(&segments, token),
            case["playlist"].as_str().unwrap(),
            "{name}"
        );
    }
}

#[test]
fn ffmpeg_gets_node_s_arguments_and_a_few_more() {
    let all = recorded();
    let cases = all["remux"]["processes"].as_array().unwrap();
    assert!(cases.len() >= 6);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let tracks = case["audioTracks"].as_array().unwrap();
        let segment = Segment {
            start: case["segment"]["start"].as_f64().unwrap(),
            duration: case["segment"]["duration"].as_f64().unwrap(),
        };
        let audio = audio_of(tracks).unwrap();
        let got = segment_arguments(Path::new("/library/film.mkv"), &segment, audio);
        let mut got: Vec<String> = got
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        // No input from the terminal, only checked formats, and nothing to read but files.
        assert_eq!(&got[..2], ["-nostdin", "-v"], "{name}");
        let at = got.iter().position(|a| a == "-format_whitelist").unwrap();
        assert_eq!(got[at + 1], FORMATS, "{name}");
        let at = got.iter().position(|a| a == "-protocol_whitelist").unwrap();
        assert_eq!(got[at + 1], "file,pipe", "{name}");
        let want: Vec<String> = case["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().replace("$FILE", "/library/film.mkv"))
            .collect();
        // A recording from before Node said these too is compared without them.
        if !want.iter().any(|a| a == "-protocol_whitelist") {
            got.retain(|a| a != "-nostdin");
            for flag in ["-format_whitelist", "-protocol_whitelist"] {
                let at = got.iter().position(|a| a == flag).unwrap();
                got.drain(at..at + 2);
            }
        }
        assert_eq!(got, want, "{name}");
    }
    // A track that cannot be named is not guessed.
    let odd = [json!({ "default": true })];
    assert_eq!(audio_of(&odd), Err("odd_value"));
    assert_eq!(audio_of(&[json!(null)]), Err("odd_value"));
    assert_eq!(audio_of(&[]), Ok(None));
}

/// A stand-in for ffprobe: what it is given decides what it does. It counts its runs in a file.
fn probe(folder: &Path) -> Programs {
    let node = std::env::var_os("NODE").unwrap_or_else(|| "node".into());
    let script = folder.join("probe.mjs");
    let code = "import fs from 'node:fs';const a=process.argv.slice(2);const f=a.at(-1);\
        fs.appendFileSync(process.argv[1]+'.log','x');\
        if(f.endsWith('hang')){setInterval(()=>{},1000);}\
        else if(f.endsWith('fail')){process.stdout.write('0.0,K_\\n');process.exit(1);}\
        else{if(f.endsWith('slow'))await new Promise(r=>setTimeout(r,400));\
        process.stdout.write('6.2,K_\\r\\n1.5,__\\n0.0,K_\\nN/A,K_\\n12.5004,K__\\n');}";
    std::fs::write(&script, code).unwrap();
    Programs {
        probe: vec![node.clone(), script.clone().into_os_string()],
        convert: vec![node, script.into_os_string()],
    }
}

fn runs(folder: &Path) -> usize {
    std::fs::read_to_string(folder.join("probe.mjs.log")).map_or(0, |log| log.len())
}

fn folder(name: &str) -> std::path::PathBuf {
    let folder = std::env::temp_dir().join(format!("pc-hls-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

fn tools(folder: &Path, bounds: Bounds, told: &Arc<Mutex<Vec<Value>>>) -> Arc<Tools> {
    let told = told.clone();
    let store: Store = Arc::new(move |message| locked(&told).push(message));
    Arc::new(Tools::with(probe(folder), Some(store), bounds))
}

#[tokio::test]
async fn keyframes_are_read_once_and_handed_to_the_store() {
    let folder = folder("once");
    let told = Arc::default();
    let tools = tools(&folder, Bounds::default(), &told);
    let path = folder.join("film-ok");
    let (first, second) = tokio::join!(
        tools.keyframes(7, 1000, None, &path, Duration::from_secs(20)),
        tools.keyframes(7, 1000, None, &path, Duration::from_secs(20)),
    );
    let times = [0.0, 6.2, 12.5];
    let want = Got::Ready(Some(Arc::new(times.to_vec())));
    assert_eq!(first, want);
    assert_eq!(second, want);
    assert_eq!(runs(&folder), 1, "one run for both");
    let told = locked(&told).clone();
    assert_eq!(told.len(), 1);
    assert_eq!(
        told[0],
        json!({ "file": 7, "size": 1000, "times": [0, 6.2, 12.5] })
    );
    // Now they are kept: no run, and only for the file as it was read.
    let again = tools
        .keyframes(7, 1000, None, &path, Duration::from_secs(1))
        .await;
    assert_eq!(again, want);
    assert_eq!(runs(&folder), 1);
    assert!(tools.kept_of(7, 1001).is_none());
    assert!(locked(&tools.jobs).is_empty());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test]
async fn a_failed_reading_gives_none_and_a_slow_one_goes_on_without_the_one_who_waited() {
    let folder = folder("failed");
    let told = Arc::default();
    let tools = tools(&folder, Bounds::default(), &told);
    let failed = tools
        .keyframes(
            1,
            10,
            None,
            &folder.join("film-fail"),
            Duration::from_secs(20),
        )
        .await;
    assert_eq!(failed, Got::Ready(None));
    assert!(locked(&told).is_empty(), "nothing is stored for it");
    // 400 ms of work, 50 ms waited for.
    let slow = folder.join("film-slow");
    let later = tools
        .keyframes(2, 10, None, &slow, Duration::from_millis(50))
        .await;
    assert_eq!(later, Got::Later);
    let done = tools
        .keyframes(2, 10, None, &slow, Duration::from_secs(20))
        .await;
    assert!(matches!(done, Got::Ready(Some(_))));
    assert_eq!(runs(&folder), 2, "the failed one and the slow one, once");
    assert_eq!(locked(&told).len(), 1);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test]
async fn a_reading_nobody_asks_for_any_more_ends() {
    let folder = folder("idle");
    let told = Arc::default();
    let bounds = Bounds {
        read_idle: Duration::from_millis(100),
        read_look: Duration::from_millis(20),
        ..Bounds::default()
    };
    let tools = tools(&folder, bounds, &told);
    let path = folder.join("film-hang");
    let first = tools
        .keyframes(3, 10, None, &path, Duration::from_millis(30))
        .await;
    assert_eq!(first, Got::Later);
    for _ in 0..100 {
        if locked(&tools.jobs).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(locked(&tools.jobs).is_empty(), "the job is over");
    assert!(locked(&told).is_empty());
    assert!(tools.kept_of(3, 10).is_none());
    // Asked again, it is read anew.
    let again = tools
        .keyframes(3, 10, None, &path, Duration::from_millis(30))
        .await;
    assert_eq!(again, Got::Later);
    assert_eq!(locked(&tools.jobs).len(), 1);
    std::fs::remove_dir_all(&folder).unwrap();
}

/// A stand-in for ffmpeg: the last argument says what it writes.
fn converter(folder: &Path) -> Programs {
    let node = std::env::var_os("NODE").unwrap_or_else(|| "node".into());
    let script = folder.join("cut.mjs");
    let code = "const m=process.argv.at(-1);const w=(n)=>process.stdout.write(Buffer.alloc(n,7));\
        if(m==='ok')w(3000);else if(m==='fail'){w(3000);process.exitCode=1;}\
        else if(m==='big')w(300000);else if(m==='mid')w(200000);else if(m==='hang')setInterval(()=>{},1000);";
    std::fs::write(&script, code).unwrap();
    Programs {
        probe: vec![node.clone(), script.clone().into_os_string()],
        convert: vec![node, script.into_os_string()],
    }
}

async fn whole(tools: &Tools, text: &str) -> Whole {
    match tools.segment(&mode(text), Box::new(())).await {
        Ok(Out::Whole(whole)) => whole,
        _ => panic!("not whole"),
    }
}

async fn drain(mut body: impl hyper::body::Body<Data = Bytes, Error = BoxError> + Unpin) -> usize {
    let mut all = 0;
    while let Some(frame) = body.frame().await {
        all += frame
            .ok()
            .and_then(|f| f.into_data().ok())
            .map_or(0, |d| d.len());
    }
    all
}

fn mode(text: &str) -> Vec<OsString> {
    words(&[text])
}

#[tokio::test]
async fn a_segment_is_sent_only_when_ffmpeg_ended_well() {
    let folder = folder("whole");
    let tools = Tools::with(converter(&folder), None, Bounds::default());
    let whole = whole(&tools, "ok").await;
    assert_eq!(whole.len, 3000);
    // Cut off by a failure, or empty: no answer a player could take for a whole segment.
    assert!(matches!(
        tools.segment(&mode("fail"), Box::new(())).await,
        Err(Cut::Failed)
    ));
    assert!(matches!(
        tools.segment(&mode("empty"), Box::new(())).await,
        Err(Cut::Failed)
    ));
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test]
async fn a_segment_is_kept_in_bounded_memory_given_back_when_it_is_gone() {
    let folder = folder("memory");
    let bounds = Bounds {
        segment_max: 100_000,
        ..Bounds::default()
    };
    let tools = Tools::with(converter(&folder), None, bounds);
    // Longer than one may be: sent as it comes, whole in the end, and the memory is back.
    let Ok(Out::Live(live)) = tools.segment(&mode("big"), Box::new(())).await else {
        panic!("not live");
    };
    let total = Bounds::default().buffer_total / 1024;
    assert!(tools.buffer.available_permits() < total);
    assert_eq!(drain(live).await, 300_000);
    assert_eq!(tools.buffer.available_permits(), total);
    let bounds = Bounds {
        buffer_total: 8 * 1024,
        ..Bounds::default()
    };
    let tools = Tools::with(converter(&folder), None, bounds);
    let first = whole(&tools, "ok").await;
    assert_eq!(tools.buffer.available_permits(), 8 - 3);
    // No memory left for all together: a second one is asked to come back.
    assert!(matches!(
        tools.segment(&mode("big"), Box::new(())).await,
        Err(Cut::Busy)
    ));
    assert_eq!(tools.buffer.available_permits(), 8 - 3);
    drop(first);
    assert_eq!(tools.buffer.available_permits(), 8);
    std::fs::remove_dir_all(&folder).unwrap();
}

/// ffmpeg closes what it writes before its status is there.
#[cfg(unix)]
#[tokio::test]
async fn a_segment_sent_as_it_comes_breaks_off_when_ffmpeg_fails() {
    let code = "head -c 300000 /dev/zero; exec 1>&-; sleep 0.3; exit 1";
    let programs = Programs {
        probe: Vec::new(),
        convert: words(&["sh", "-c", code, "sh"]),
    };
    let bounds = Bounds {
        segment_max: 100_000,
        ..Bounds::default()
    };
    let tools = Tools::with(programs, None, bounds);
    let Ok(Out::Live(mut live)) = tools.segment(&mode("x"), Box::new(())).await else {
        panic!("not live");
    };
    let mut is_broken = false;
    while let Some(frame) = live.frame().await {
        is_broken = frame.is_err();
        if is_broken {
            break;
        }
    }
    assert!(is_broken);
}

#[tokio::test]
async fn a_slow_ffmpeg_ends_at_its_limit_and_gives_nothing() {
    let folder = folder("limit");
    let bounds = Bounds {
        segment_limit: Duration::from_millis(200),
        ..Bounds::default()
    };
    let tools = Tools::with(converter(&folder), None, bounds);
    assert!(matches!(
        tools.segment(&mode("hang"), Box::new(())).await,
        Err(Cut::Failed)
    ));
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test]
async fn a_link_has_one_place_and_its_entry_goes_with_it() {
    let bounds = Bounds {
        turn: Duration::from_millis(50),
        ..Bounds::default()
    };
    let tools = Tools::with(Programs::default(), None, bounds);
    let first = tools.link("a").await.unwrap();
    // The same link waits (and is refused when it waits too long), another does not.
    assert!(tools.link("a").await.is_none());
    let other = tools.link("b").await.unwrap();
    drop(other);
    assert_eq!(locked(&tools.links).len(), 1);
    drop(first);
    assert!(locked(&tools.links).is_empty());
    assert!(tools.link("a").await.is_some());
}

/// The waits for a link and for a place are one wait, not one after the other.
#[tokio::test]
async fn a_segment_waits_once_for_all_its_places() {
    let bounds = Bounds {
        turn: Duration::from_secs(1),
        ..Bounds::default()
    };
    let tools = Tools::with(Programs::default(), None, bounds);
    let link = tools.link("a").await.unwrap();
    let all = u32::try_from(SEGMENT_PLACES).unwrap();
    let busy = tools
        .segments
        .clone()
        .acquire_many_owned(all)
        .await
        .unwrap();
    let started = Instant::now();
    let frees = async {
        sleep(Duration::from_millis(700)).await;
        drop(link);
    };
    let (places, ()) = tokio::join!(tools.places("a"), frees);
    assert!(places.is_none());
    assert!(started.elapsed() < Duration::from_millis(1500));
    assert!(locked(&tools.links).is_empty(), "the link is free again");
    drop(busy);
    assert!(tools.places("a").await.is_some());
}

#[tokio::test]
async fn slow_viewers_do_not_hold_the_places_of_the_others() {
    // The places are given back when ffmpeg has ended, whatever the app does with the bytes: four segments
    // that nobody takes yet, and a fifth is made at once.
    let folder = folder("slow");
    let tools = Tools::with(converter(&folder), None, Bounds::default());
    let mut untaken = Vec::new();
    for _ in 0..SEGMENT_PLACES + 1 {
        let place = tools.turn(&tools.segments).await.unwrap();
        untaken.push(whole(&tools, "ok").await);
        drop(place);
    }
    assert_eq!(tools.segments.available_permits(), SEGMENT_PLACES);
    assert_eq!(untaken.len(), SEGMENT_PLACES + 1);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test]
async fn a_segment_goes_out_in_pieces_and_its_memory_is_counted_until_the_last() {
    let folder = folder("pieces");
    let tools = Tools::with(converter(&folder), None, Bounds::default());
    let total = Bounds::default().buffer_total / 1024;
    let mut body = whole(&tools, "mid").await;
    assert_eq!(body.len, 200_000);
    // Counted once, as it was given (not twice, as a growing buffer would take).
    let held = total - tools.buffer.available_permits();
    assert!((195..=200 + body.pieces.len()).contains(&held), "{held}");
    let (mut seen, mut count) = (0, 0);
    while let Some(frame) = body.frame().await {
        let piece = frame.ok().unwrap().into_data().unwrap();
        assert!(piece.len() <= PIECE);
        seen += piece.len();
        count += 1;
        let left = tools.buffer.available_permits();
        if seen < 200_000 {
            assert!(left < total, "still counted");
        }
    }
    assert_eq!((seen, count > 3), (200_000, true));
    assert_eq!(tools.buffer.available_permits(), total);
    std::fs::remove_dir_all(&folder).unwrap();
}
