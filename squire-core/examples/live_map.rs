//! Draws the party's current area and position from a running game, read
//! through DOSBox Staging's web API.
//!
//! ```text
//! cargo run -p squire-core --example live_map -- --api 127.0.0.1:8086 --svg map.svg
//! cargo run -p squire-core --example live_map -- --api 127.0.0.1:8086 --serve 0.0.0.0:8802
//! ```
//!
//! `--game ID` picks the game table, `champions-of-krynn` by default. With
//! `--game-dat PATH` to Gold Box Companion's `Game.dat` for the game, each
//! wall type is drawn the way Gold Box Companion draws it. Without it, every
//! wall type is a wall or a door. The file is read, never copied.

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use squire_core::Error;
use squire_core::automap::{AREA_SIDE, Automap, Edge, MapReader, Side, WallModes};
use squire_core::games;
use squire_core::http::HttpReader;

const CELL: f32 = 32.0;
const MARGIN: f32 = 24.0;
const POLL: Duration = Duration::from_millis(250);

struct Args {
    api: SocketAddr,
    game: String,
    game_dat: Option<Vec<u8>>,
    svg: Option<String>,
    serve: Option<SocketAddr>,
}

fn args() -> Result<Args, String> {
    let mut api = None;
    let mut game = "champions-of-krynn".to_string();
    let mut game_dat = None;
    let mut svg = None;
    let mut serve = None;
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--api" => api = Some(value()?.parse().map_err(|e| format!("--api: {e}"))?),
            "--game" => game = value()?,
            "--game-dat" => {
                let path = value()?;
                game_dat = Some(std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?);
            }
            "--svg" => svg = Some(value()?),
            "--serve" => serve = Some(value()?.parse().map_err(|e| format!("--serve: {e}"))?),
            other => return Err(format!("unknown flag {other}")),
        }
    }
    let api = api.ok_or("--api HOST:PORT is required")?;
    if svg.is_none() == serve.is_none() {
        return Err("give one of --svg FILE or --serve HOST:PORT".into());
    }
    Ok(Args {
        api,
        game,
        game_dat,
        svg,
        serve,
    })
}

fn main() {
    let args = match args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("live_map: {e}");
            std::process::exit(2);
        }
    };
    let Some(layout) = games::find(&args.game).and_then(|g| g.map) else {
        eprintln!("live_map: no map layout for game `{}`", args.game);
        std::process::exit(2);
    };
    let mut maps = MapReader::new(HttpReader::new(args.api), layout);
    let mut modes = Modes::new(args.game_dat);

    if let Some(path) = args.svg {
        let drawing = match maps.read() {
            Ok(Some(automap)) => draw(&automap, &modes.for_map(&automap)),
            Ok(None) => message("no area: the game is not loaded, or the party is not in an area"),
            Err(e) => {
                eprintln!("live_map: {e}");
                std::process::exit(1);
            }
        };
        std::fs::write(&path, drawing).expect("write the SVG");
        return;
    }

    let latest = Arc::new(Mutex::new(message("waiting for the game")));
    let listener = TcpListener::bind(args.serve.unwrap()).expect("bind --serve");
    eprintln!(
        "live_map: serving on http://{}/",
        listener.local_addr().unwrap()
    );
    let shown = Arc::clone(&latest);
    thread::spawn(move || serve(listener, shown));

    loop {
        let drawing = match maps.read() {
            Ok(Some(automap)) => draw(&automap, &modes.for_map(&automap)),
            Ok(None) => message("no area: the game is not loaded, or the party is not in an area"),
            Err(Error::EmulatorGone { .. }) => {
                *latest.lock().unwrap() = message("DOSBox exited");
                eprintln!("live_map: DOSBox exited");
                thread::sleep(Duration::from_secs(2));
                return;
            }
            Err(e) => message(&e.to_string()),
        };
        *latest.lock().unwrap() = drawing;
        thread::sleep(POLL);
    }
}

/// The wall modes for the current walls, looked up in `Game.dat` again only
/// when the walls change. The area number is read apart from the walls, so a
/// poll during an area change can pair the new number with the old walls.
struct Modes {
    game_dat: Option<Vec<u8>>,
    last: Option<(Vec<u8>, WallModes)>,
}

impl Modes {
    fn new(game_dat: Option<Vec<u8>>) -> Self {
        Modes {
            game_dat,
            last: None,
        }
    }

    fn for_map(&mut self, automap: &Automap) -> WallModes {
        let walls = &automap.map.bytes()[..0x200];
        match &self.last {
            Some((w, modes)) if w == walls => *modes,
            _ => {
                let modes = self
                    .game_dat
                    .as_deref()
                    .and_then(|file| WallModes::from_game_dat(file, &automap.map))
                    .unwrap_or_default();
                self.last = Some((walls.to_vec(), modes));
                modes
            }
        }
    }
}

fn serve(listener: TcpListener, latest: Arc<Mutex<String>>) {
    for stream in listener.incoming().flatten() {
        // A client that sends nothing must not hold up the others.
        if stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .is_err()
        {
            continue;
        }
        let mut request = String::new();
        if BufReader::new(&stream)
            .take(8192)
            .read_line(&mut request)
            .is_err()
        {
            continue;
        }
        let path = request.split_whitespace().nth(1).unwrap_or("/");
        let (kind, body) = if path.starts_with("/map.svg") {
            ("image/svg+xml", latest.lock().unwrap().clone())
        } else {
            ("text/html; charset=utf-8", PAGE.to_string())
        };
        let mut stream = stream;
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }
}

const PAGE: &str = r#"<!doctype html>
<title>Squire live map</title>
<body style="background:#111;margin:0;display:grid;place-items:center;min-height:100vh">
<div id="map"></div>
<script>
async function tick() {
  try {
    const r = await fetch('/map.svg', {cache: 'no-store'});
    document.getElementById('map').innerHTML = await r.text();
  } catch (e) {}
  setTimeout(tick, 250);
}
tick();
</script>
"#;

fn size() -> f32 {
    MARGIN + AREA_SIDE as f32 * CELL + 8.0
}

fn svg_open(out: &mut String, extra_height: f32) {
    let w = size();
    let h = size() + extra_height;
    let _ = write!(
        out,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" font-family="monospace" font-size="11"><rect width="{w}" height="{h}" fill="#151515"/>"##
    );
}

fn message(text: &str) -> String {
    let mut out = String::new();
    svg_open(&mut out, 24.0);
    let _ = write!(
        out,
        r##"<text x="{}" y="{}" fill="#ccc" text-anchor="middle">{}</text></svg>"##,
        size() / 2.0,
        size() / 2.0,
        escape(text)
    );
    out
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;")
}

/// Draws the area from above: north up, x to the right, y down, as the game
/// numbers its squares.
fn draw(automap: &Automap, modes: &WallModes) -> String {
    let map = &automap.map;
    let loc = automap.location;
    let mut out = String::new();
    svg_open(&mut out, 24.0);

    for i in 0..AREA_SIDE {
        let c = MARGIN + (i as f32 + 0.5) * CELL;
        let _ = write!(
            out,
            r##"<text x="{c}" y="16" fill="#777" text-anchor="middle">{i}</text><text x="12" y="{}" fill="#777" text-anchor="middle">{i}</text>"##,
            c + 4.0
        );
    }
    for y in 0..=AREA_SIDE {
        for x in 0..=AREA_SIDE {
            let _ = write!(
                out,
                r##"<circle cx="{}" cy="{}" r="1" fill="#333"/>"##,
                MARGIN + x as f32 * CELL,
                MARGIN + y as f32 * CELL
            );
        }
    }

    let px = MARGIN + (loc.x as f32 + 0.5) * CELL;
    let py = MARGIN + (loc.y as f32 + 0.5) * CELL;
    let _ = write!(
        out,
        r##"<rect x="{}" y="{}" width="{CELL}" height="{CELL}" fill="#3a2020"/>"##,
        px - CELL / 2.0,
        py - CELL / 2.0
    );

    for y in 0..AREA_SIDE {
        for x in 0..AREA_SIDE {
            for side in Side::ALL {
                edge(&mut out, x, y, side, map.edge(x, y, side, modes));
            }
        }
    }

    let _ = write!(
        out,
        r##"<polygon points="0,-11 8,9 0,4 -8,9" fill="#ff5a4a" transform="translate({px} {py}) rotate({})"/>"##,
        loc.facing.degrees()
    );
    let _ = write!(
        out,
        r##"<text x="{MARGIN}" y="{}" fill="#ccc">{}area {}   x {} y {}   facing {:?}</text></svg>"##,
        size() + 12.0,
        loc.geo.map(|g| format!("GEO {g} ")).unwrap_or_default(),
        loc.area,
        loc.x,
        loc.y,
        loc.facing
    );
    out
}

/// Draws one side just inside its own square, because the square across the
/// edge can show something else there, such as a wall behind a door.
fn edge(out: &mut String, x: u8, y: u8, side: Side, edge: Edge) {
    const INSET: f32 = 2.0;
    let x0 = MARGIN + x as f32 * CELL;
    let y0 = MARGIN + y as f32 * CELL;
    let (x1, y1) = (x0 + CELL, y0 + CELL);
    let (a, b) = match side {
        Side::North => ((x0, y0 + INSET), (x1, y0 + INSET)),
        Side::South => ((x0, y1 - INSET), (x1, y1 - INSET)),
        Side::West => ((x0 + INSET, y0), (x0 + INSET, y1)),
        Side::East => ((x1 - INSET, y0), (x1 - INSET, y1)),
    };
    let line = |out: &mut String, (ax, ay): (f32, f32), (bx, by): (f32, f32), style: &str| {
        let _ = write!(
            out,
            r##"<line x1="{ax}" y1="{ay}" x2="{bx}" y2="{by}" {style}/>"##
        );
    };
    let towards = |from: (f32, f32), to: (f32, f32), part: f32| {
        (
            from.0 + (to.0 - from.0) * part,
            from.1 + (to.1 - from.1) * part,
        )
    };
    const WALL: &str = r##"stroke="#e6e6e6" stroke-width="2" stroke-linecap="square""##;
    match edge {
        Edge::Open => {}
        Edge::Faint => line(
            out,
            a,
            b,
            r##"stroke="#8a8a8a" stroke-width="1" stroke-dasharray="2 3""##,
        ),
        Edge::Arch => {
            line(out, a, towards(a, b, 0.2), WALL);
            line(out, towards(b, a, 0.2), b, WALL);
        }
        Edge::Wall => line(out, a, b, WALL),
        Edge::Door => {
            line(out, a, towards(a, b, 0.25), WALL);
            line(out, towards(b, a, 0.25), b, WALL);
            line(
                out,
                towards(a, b, 0.25),
                towards(a, b, 0.75),
                r##"stroke="#d9a441" stroke-width="4""##,
            );
        }
    }
}
