//! Builds the openHEMS website: a static page in English and one in German, with the
//! device list taken from the catalog openHEMS ships with.
//!
//! `openhems-site --out site/dist --demo https://demo.openhems.net/`

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Parser;

#[derive(Parser)]
#[command(about = "Builds the openHEMS website")]
struct Args {
    /// Output folder.
    #[arg(long, default_value = "site/dist")]
    out: PathBuf,
    /// Address of the live demo.
    #[arg(long, default_value = "https://demo.openhems.net/")]
    demo: String,
    /// Folder with the site's images and fonts.
    #[arg(long, default_value = "site/assets")]
    assets: PathBuf,
}

const REPO: &str = "https://github.com/frane/openhems";

struct Text {
    lang: &'static str,
    other_href: &'static str,
    other_label: &'static str,
    other_lang: &'static str,
    title: &'static str,
    description: &'static str,
    headline: &'static str,
    sub: &'static str,
    demo: &'static str,
    install: &'static str,
    install_href: &'static str,
    runs: &'static str,
    nav_demo: &'static str,
    nav_devices: &'static str,
    app_h: &'static str,
    app_intro: &'static str,
    shot_plan: &'static str,
    shot_devices: &'static str,
    devices_h: &'static str,
    devices_intro: &'static str,
    legend_doc: &'static str,
    legend_hw: &'static str,
    cloud: &'static str,
    search_ph: &'static str,
    found: &'static str,
    none: &'static str,
    none_link: &'static str,
    local_only: &'static str,
    cats: [&'static str; 7],
    validate_h: &'static str,
    validate: &'static str,
    validate_link: &'static str,
    validate_href: &'static str,
    footer: &'static str,
    alt_home: &'static str,
    alt_phone: &'static str,
}

const EN: Text = Text {
    lang: "en",
    other_href: "de/",
    other_label: "Deutsch",
    other_lang: "de",
    title: "openHEMS: your home energy, under your control",
    description: "Open-source home energy management. See where your solar power goes and plan when your battery, heat pump and car use it. Runs at home, no cloud account.",
    headline: "Your home energy, under your control.",
    sub: "See where your solar power goes. Plan when your battery, heat pump and car use it.",
    demo: "Open the live demo",
    install: "Install locally",
    install_href: "https://github.com/frane/openhems/blob/main/docs/install.md",
    runs: "Open source. Runs at home on a small computer, a Raspberry Pi is enough. No cloud account, no subscription.",
    nav_demo: "Live demo",
    nav_devices: "Devices",
    app_h: "The app in the demo is the real one",
    app_intro: "The live demo runs openHEMS itself against a simulated house with solar panels, a battery, a heat pump and an electric car. Only the house, the weather and the market prices are simulated. Every visitor gets a house of their own.",
    shot_plan: "The plan for the next hours: sun, prices, battery and when each device runs.",
    shot_devices: "Each device with what openHEMS plans for it in the next 24 hours and where its data comes from.",
    devices_h: "Devices",
    devices_intro: "What openHEMS can read and control, taken from the list in the app. Each entry follows its manufacturer's documentation. Entries confirmed on real hardware are marked as such.",
    legend_doc: "Built from the manufacturer's documentation",
    legend_hw: "Confirmed on hardware",
    search_ph: "Search: brand, model or kind of device (wallbox, heat pump, battery)",
    found: "{n} devices",
    none: "No device matches.",
    none_link: "Ask for it on GitHub",
    local_only: "Local only, without cloud",
    cloud: "cloud",
    cats: [
        "Wallboxes",
        "Cars",
        "Heat pumps and heating rods",
        "Solar and batteries",
        "Plugs and switches",
        "Meters",
        "Other",
    ],
    validate_h: "Help confirm your device",
    validate: "Run openHEMS with your device and tell us what it shows. One report is enough to mark a device as confirmed, and if something is off, the logs let us fix it.",
    validate_link: "How to send a report",
    validate_href: "https://github.com/frane/openhems/blob/main/docs/bug-reports.md",
    footer: "openHEMS is open source under the Apache License 2.0.",
    alt_home: "The openHEMS app: the house with solar, battery, heat pump and car, and where the power goes right now.",
    alt_phone: "The openHEMS app on a phone.",
};

const DE: Text = Text {
    lang: "de",
    other_href: "../",
    other_label: "English",
    other_lang: "en",
    title: "openHEMS: Deine Hausenergie unter deiner Kontrolle",
    description: "Open-Source-Energiemanagement fürs Haus. Sieh, wohin dein Solarstrom fließt, und plane, wann Speicher, Wärmepumpe und Auto ihn nutzen. Läuft zu Hause, ohne Cloud-Konto.",
    headline: "Deine Hausenergie unter deiner Kontrolle.",
    sub: "Sieh, wohin dein Solarstrom fließt. Plane, wann Speicher, Wärmepumpe und Auto ihn nutzen.",
    demo: "Live-Demo öffnen",
    install: "Lokal installieren",
    install_href: "https://github.com/frane/openhems/blob/main/docs/install.md",
    runs: "Open Source. Läuft zu Hause auf einem kleinen Rechner, ein Raspberry Pi reicht. Kein Cloud-Konto, kein Abo.",
    nav_demo: "Live-Demo",
    nav_devices: "Geräte",
    app_h: "Die App in der Demo ist die echte",
    app_intro: "Die Live-Demo führt openHEMS selbst aus, mit einem simulierten Haus mit Solaranlage, Speicher, Wärmepumpe und E-Auto. Simuliert sind nur das Haus, das Wetter und die Strompreise. Jeder Besuch bekommt ein eigenes Haus.",
    shot_plan: "Der Plan für die nächsten Stunden: Sonne, Preise, Speicher und wann welches Gerät läuft.",
    shot_devices: "Jedes Gerät mit dem, was openHEMS in den nächsten 24 Stunden damit vorhat, und woher seine Daten kommen.",
    devices_h: "Geräte",
    devices_intro: "Was openHEMS lesen und steuern kann, aus der Liste in der App. Jeder Eintrag folgt der Dokumentation seines Herstellers. Einträge, die an echter Hardware bestätigt sind, sind so markiert.",
    legend_doc: "Nach Herstellerdokumentation gebaut",
    legend_hw: "An Hardware bestätigt",
    search_ph: "Suche: Marke, Modell oder Geräteart (Wallbox, Wärmepumpe, Speicher)",
    found: "{n} Geräte",
    none: "Kein Gerät passt.",
    none_link: "Auf GitHub anfragen",
    local_only: "Nur lokal, ohne Cloud",
    cloud: "Cloud",
    cats: [
        "Wallboxen",
        "Autos",
        "Wärmepumpen und Heizstäbe",
        "Solar und Speicher",
        "Steckdosen und Schalter",
        "Zähler",
        "Sonstiges",
    ],
    validate_h: "Hilf, dein Gerät zu bestätigen",
    validate: "Lass openHEMS mit deinem Gerät laufen und sag uns, was es anzeigt. Ein Bericht reicht, um ein Gerät als bestätigt zu markieren, und wenn etwas nicht stimmt, helfen uns die Logs beim Beheben.",
    validate_link: "So schickst du einen Bericht",
    validate_href: "https://github.com/frane/openhems/blob/main/docs/bug-reports.de.md",
    footer: "openHEMS ist Open Source unter der Apache License 2.0.",
    alt_home: "Die openHEMS-App: das Haus mit Solaranlage, Speicher, Wärmepumpe und Auto, und wohin der Strom gerade fließt.",
    alt_phone: "Die openHEMS-App auf dem Handy.",
};

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The category a device is listed under: the first of its kinds in this order.
fn category(kinds: &[String]) -> usize {
    let has = |k: &[&str]| kinds.iter().any(|x| k.contains(&x.as_str()));
    if has(&["wallbox"]) {
        0
    } else if has(&["vehicle"]) {
        1
    } else if has(&["heat_pump", "heating_rod"]) {
        2
    } else if has(&["pv", "inverter", "battery"]) {
        3
    } else if has(&["load", "appliance"]) {
        4
    } else if has(&["grid", "meter"]) {
        5
    } else {
        6
    }
}

struct Device {
    vendor: String,
    model: String,
    products: Vec<String>,
    cloud: bool,
    confirmed: bool,
    search: String,
}

fn devices() -> [Vec<Device>; 7] {
    let mut cats: [Vec<Device>; 7] = Default::default();
    for e in openhems_drivers::catalog() {
        let kinds = openhems_drivers::catalog_kinds(e);
        cats[category(&kinds)].push(Device {
            vendor: e.vendor.clone(),
            model: e.model.clone(),
            products: e.products.clone(),
            cloud: e.cloud || e.id.starts_with("vehicle-"),
            // No device has a hardware report yet; reports flip this per entry.
            confirmed: false,
            search: e.search_text(),
        });
    }
    for c in &mut cats {
        c.sort_by(|a, b| {
            (a.vendor.to_lowercase(), a.model.to_lowercase())
                .cmp(&(b.vendor.to_lowercase(), b.model.to_lowercase()))
        });
    }
    cats
}

/// Device search on the page: the same rules as in the app (word starts; from five
/// letters also parts of words and one typo), accents ignored.
const JS: &str = r#"(function(){
var q=document.getElementById('q'),loc=document.getElementById('loc'),cnt=document.getElementById('cnt'),none=document.getElementById('none');
var secs=[].slice.call(document.querySelectorAll('#list details'));
function fold(s){return s.toLowerCase().replace(/ß/g,'ss').replace(/æ/g,'ae').replace(/ø/g,'o').normalize('NFD').replace(/[\u0300-\u036f]/g,'').split(/[^a-z0-9]+/).filter(Boolean)}
function edit1(a,b){if(a===b)return true;var la=a.length,lb=b.length;if(Math.abs(la-lb)>1)return false;var i=0;while(i<Math.min(la,lb)&&a[i]===b[i])i++;
if(la===lb)return a.slice(i+1)===b.slice(i+1)||(i+1<la&&a[i]===b[i+1]&&a[i+1]===b[i]&&a.slice(i+2)===b.slice(i+2));return la>lb?a.slice(i+1)===b.slice(i):a.slice(i)===b.slice(i+1)}
function near(w,h){var n=[h.length,w.length-1,w.length,w.length+1];for(var k=0;k<n.length;k++){if(n[k]<=h.length&&n[k]>=4&&edit1(w,h.slice(0,n[k])))return true}return false}
function hit(ws,hay){return ws.every(function(w){return hay.some(function(h){return h.indexOf(w)===0})||(w.length>=5&&hay.some(function(h){return h.indexOf(w)>=0||near(w,h)}))})}
function run(){var ws=fold(q.value),only=loc.checked,total=0;
secs.forEach(function(d){var n=0;[].forEach.call(d.querySelectorAll('li'),function(li){var ok=(!only||li.dataset.c!=='1')&&(!ws.length||hit(ws,li.dataset.s.split(' ')));li.hidden=!ok;if(ok)n++});
d.hidden=n===0;d.querySelector('.n').textContent=n;if(ws.length||only){d.open=n>0&&ws.length>0}total+=n});
cnt.textContent=(ws.length||only)?'FOUND'.replace('{n}',total):'';none.hidden=total>0}
q.addEventListener('input',run);loc.addEventListener('change',run);
if(location.hash.indexOf('#q=')===0){q.value=decodeURIComponent(location.hash.slice(3));run()}
})();"#;

const CSS: &str = r#"
@font-face{font-family:"Mona Sans";font-style:normal;font-display:swap;font-weight:200 900;font-stretch:75% 125%;src:url(ASSETS/mona-latin-ext.woff2) format("woff2-variations");unicode-range:U+0100-02BA,U+02BD-02C5,U+02C7-02CC,U+02CE-02D7,U+02DD-02FF,U+0304,U+0308,U+0329,U+1D00-1DBF,U+1E00-1E9F,U+1EF2-1EFF,U+2020,U+20A0-20AB,U+20AD-20C0,U+2113,U+2C60-2C7F,U+A720-A7FF}
@font-face{font-family:"Mona Sans";font-style:normal;font-display:swap;font-weight:200 900;font-stretch:75% 125%;src:url(ASSETS/mona-latin.woff2) format("woff2-variations");unicode-range:U+0000-00FF,U+0131,U+0152-0153,U+02BB-02BC,U+02C6,U+02DA,U+02DC,U+0304,U+0308,U+0329,U+2000-206F,U+20AC,U+2122,U+2191,U+2193,U+2212,U+2215,U+FEFF,U+FFFD}
:root{--bg:#faf7ef;--surface:#fffdf8;--border:#e7e2d4;--rule:#f0ebdf;--ink:#171727;--ink-2:#555467;--ink-3:#8b899a;--brand:#1914bf;--brand-ink:#110d8f;--brand-tint:#e7e6f8;color-scheme:light}
*{box-sizing:border-box}
html{-webkit-text-size-adjust:100%}
body{margin:0;background:var(--bg);color:var(--ink);font:17px/1.55 "Mona Sans",ui-sans-serif,system-ui,-apple-system,"Segoe UI",sans-serif;font-stretch:100%}
a{color:var(--brand)}
a:focus-visible,summary:focus-visible{outline:3px solid var(--brand);outline-offset:3px;border-radius:6px}
.wrap{max-width:1180px;margin:0 auto;padding:0 24px}
header.top{display:flex;align-items:center;justify-content:space-between;gap:16px;padding:22px 0}
header.top img{height:38px;width:auto;display:block}
header.top nav{display:flex;gap:22px;align-items:center;font-size:15.5px}
header.top nav a{color:var(--ink);text-decoration:none}
header.top nav a:hover{color:var(--brand)}
.hero{display:grid;grid-template-columns:minmax(0,5fr) minmax(0,7fr);gap:56px;align-items:center;padding:40px 0 72px}
h1{font-size:clamp(2.6rem,5.6vw,4.6rem);line-height:1.02;font-weight:780;font-stretch:108%;letter-spacing:-.022em;margin:0 0 22px;max-width:11ch}
.sub{font-size:1.28rem;line-height:1.45;color:var(--ink-2);margin:0 0 32px;max-width:32ch}
.actions{display:flex;flex-wrap:wrap;gap:14px 26px;align-items:center;margin-bottom:28px}
.btn{display:inline-block;background:var(--brand);color:var(--bg);text-decoration:none;font-weight:620;padding:14px 24px;border-radius:999px}
.btn:hover{background:var(--brand-ink)}
.link{color:var(--ink);font-weight:600;text-decoration:none;border-bottom:2px solid var(--border);padding-bottom:2px}
.link:hover{border-color:var(--brand)}
.runs{color:var(--ink-2);font-size:15px;max-width:40ch;margin:0}
.stage{position:relative;padding-bottom:44px}
.stage .desk{display:block;width:100%;height:auto;border-radius:16px;border:1px solid var(--border);background:var(--surface)}
.stage .phone{position:absolute;left:-36px;bottom:0;width:24%;min-width:120px;height:auto;border-radius:24px;border:6px solid var(--ink);background:var(--ink)}
section{padding:64px 0;border-top:1px solid var(--rule)}
h2{font-size:clamp(1.7rem,3vw,2.3rem);line-height:1.12;font-weight:740;font-stretch:104%;letter-spacing:-.012em;margin:0 0 14px}
.lede{color:var(--ink-2);max-width:62ch;margin:0 0 34px}
.shots{display:grid;grid-template-columns:1fr 1fr;gap:28px}
figure{margin:0}
figure img{display:block;width:100%;height:auto;border-radius:14px;border:1px solid var(--border)}
figcaption{color:var(--ink-2);font-size:15px;margin-top:10px;max-width:46ch}
.legend{display:flex;flex-wrap:wrap;gap:8px 22px;margin:0 0 26px;font-size:14.5px;color:var(--ink-2)}
.mark{display:inline-block;width:10px;height:10px;border-radius:50%;border:2px solid var(--brand);margin-right:8px;vertical-align:1px}
.mark.hw{background:var(--brand)}
details{border-top:1px solid var(--border)}
details:last-of-type{border-bottom:1px solid var(--border)}
summary{cursor:pointer;list-style:none;display:flex;justify-content:space-between;align-items:baseline;gap:12px;padding:16px 2px;font-size:1.15rem;font-weight:640}
summary::-webkit-details-marker{display:none}
summary .n{color:var(--ink-3);font-weight:500;font-size:15px;font-variant-numeric:tabular-nums}
summary::after{content:"+";color:var(--brand);font-weight:500;margin-left:auto;padding-left:14px}
details[open] summary::after{content:"\2212"}
details ul{list-style:none;margin:0;padding:0 0 22px;columns:3 260px;column-gap:32px}
details li{break-inside:avoid;padding:6px 0 6px 18px;position:relative;font-size:15px;line-height:1.4}
details li .mark{position:absolute;left:0;top:11px;width:8px;height:8px;margin:0}
details li b{font-weight:620}
details li small{display:block;color:var(--ink-3);font-size:13px}
.tag{font-size:11.5px;color:var(--ink-2);border:1px solid var(--border);border-radius:999px;padding:0 7px;margin-left:6px;vertical-align:1px}
.validate{display:grid;grid-template-columns:minmax(0,1fr) auto;gap:20px 40px;align-items:end}
.validate p{margin:0;max-width:60ch;color:var(--ink-2)}
footer{padding:34px 0 48px;border-top:1px solid var(--rule);color:var(--ink-3);font-size:14px;display:flex;flex-wrap:wrap;gap:8px 24px;justify-content:space-between}
footer a{color:var(--ink-2)}
.finder{display:flex;flex-wrap:wrap;gap:12px 22px;align-items:center;margin:0 0 18px}
.finder input[type=search]{flex:1 1 320px;font:inherit;font-size:16px;padding:12px 16px;border:1px solid var(--border);border-radius:12px;background:var(--surface);color:var(--ink)}
.finder input[type=search]:focus-visible{outline:3px solid var(--brand);outline-offset:2px}
.finder label{font-size:15px;color:var(--ink-2);display:flex;gap:8px;align-items:center}
#cnt{color:var(--ink-3);font-size:15px;font-variant-numeric:tabular-nums}
.none{color:var(--ink-2)}
@media (max-width:860px){
 .hero{grid-template-columns:1fr;gap:36px;padding:20px 0 48px}
 .stage{padding-bottom:30px;margin-left:24px}
 .stage .phone{left:-24px;width:30%}
 .shots{grid-template-columns:1fr}
 .validate{grid-template-columns:1fr}
 header.top nav{gap:16px;font-size:15px}
 header.top nav .hide-s{display:none}
 section{padding:48px 0}
}
@media (prefers-reduced-motion:no-preference){.btn,.link{transition:background-color .15s,border-color .15s}}
"#;

fn page(t: &Text, demo: &str, assets: &str) -> String {
    let cats = devices();
    let total: usize = cats.iter().map(Vec::len).sum();
    let mut list = String::new();
    for (i, c) in cats.iter().enumerate() {
        if c.is_empty() {
            continue;
        }
        let _ = write!(
            list,
            r#"<details><summary>{}<span class="n">{}</span></summary><ul>"#,
            esc(t.cats[i]),
            c.len()
        );
        for d in c {
            let products = d
                .products
                .iter()
                .filter(|p| !p.eq_ignore_ascii_case(&format!("{} {}", d.vendor, d.model)))
                .take(6)
                .map(|p| esc(p))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = write!(
                list,
                r#"<li data-s="{search}" data-c="{c}"><span class="mark{hw}" title="{title}"></span><b>{vendor}</b> {model}{cloud}{products}</li>"#,
                search = esc(&d.search),
                c = u8::from(d.cloud),
                hw = if d.confirmed { " hw" } else { "" },
                title = esc(if d.confirmed { t.legend_hw } else { t.legend_doc }),
                vendor = esc(&d.vendor),
                model = esc(&d.model),
                cloud = if d.cloud {
                    format!(r#"<span class="tag">{}</span>"#, t.cloud)
                } else {
                    String::new()
                },
                products = if products.is_empty() {
                    String::new()
                } else {
                    format!("<small>{products}</small>")
                },
            );
        }
        list.push_str("</ul></details>");
    }
    let css = CSS.replace("ASSETS", assets);
    format!(
        r##"<!doctype html>
<html lang="{lang}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title>
<meta name="description" content="{description}">
<meta name="theme-color" content="#faf7ef">
<link rel="icon" href="{assets}/openHEMS-icon.svg" type="image/svg+xml">
<link rel="alternate" hreflang="{other_lang}" href="{other_href}">
<meta property="og:title" content="{title}">
<meta property="og:description" content="{description}">
<meta property="og:image" content="{assets}/app-home.webp">
<link rel="preload" href="{assets}/mona-latin.woff2" as="font" type="font/woff2" crossorigin>
<style>{css}</style>
</head>
<body>
<div class="wrap">
<header class="top">
<a href="./" aria-label="openHEMS"><img src="{assets}/openHEMS-primary.svg" alt="openHEMS" width="127" height="38"></a>
<nav><a href="{demo}">{nav_demo}</a><a class="hide-s" href="#devices">{nav_devices}</a><a class="hide-s" href="{repo}">GitHub</a><a href="{other_href}" hreflang="{other_lang}" lang="{other_lang}">{other_label}</a></nav>
</header>
<main>
<div class="hero">
<div>
<h1>{headline}</h1>
<p class="sub">{sub}</p>
<div class="actions"><a class="btn" href="{demo}">{demo_label}</a><a class="link" href="{install_href}">{install}</a></div>
<p class="runs">{runs}</p>
</div>
<div class="stage">
<img class="desk" src="{assets}/app-home.webp" width="2880" height="1800" alt="{alt_home}">
<img class="phone" src="{assets}/app-phone.webp" width="1170" height="2532" alt="{alt_phone}" loading="lazy">
</div>
</div>
<section>
<h2>{app_h}</h2>
<p class="lede">{app_intro}</p>
<div class="shots">
<figure><img src="{assets}/app-plan.webp" width="2880" height="1800" alt="" loading="lazy"><figcaption>{shot_plan}</figcaption></figure>
<figure><img src="{assets}/app-devices.webp" width="2880" height="1800" alt="" loading="lazy"><figcaption>{shot_devices}</figcaption></figure>
</div>
</section>
<section id="devices">
<h2>{devices_h} <span style="color:var(--ink-3);font-weight:500">{total}</span></h2>
<p class="lede">{devices_intro}</p>
<p class="legend"><span><span class="mark"></span>{legend_doc}</span><span><span class="mark hw"></span>{legend_hw}</span></p>
<div class="finder"><input id="q" type="search" placeholder="{search_ph}" aria-label="{search_ph}" autocomplete="off"><label><input id="loc" type="checkbox"> {local_only}</label><span id="cnt" aria-live="polite"></span></div>
<p id="none" class="none" hidden>{none} <a href="{repo}/issues/new">{none_link}</a></p>
<div id="list">{list}</div>
<script>{js}</script>
</section>
<section class="validate">
<div><h2>{validate_h}</h2><p>{validate}</p></div>
<a class="btn" href="{validate_href}">{validate_link}</a>
</section>
</main>
<footer><span>{footer}</span><span><a href="{repo}">GitHub</a></span></footer>
</div>
</body>
</html>
"##,
        lang = t.lang,
        title = esc(t.title),
        description = esc(t.description),
        other_lang = t.other_lang,
        other_href = t.other_href,
        other_label = t.other_label,
        repo = REPO,
        demo = esc(demo),
        nav_demo = esc(t.nav_demo),
        nav_devices = esc(t.nav_devices),
        headline = esc(t.headline),
        sub = esc(t.sub),
        demo_label = esc(t.demo),
        install = esc(t.install),
        install_href = t.install_href,
        runs = esc(t.runs),
        alt_home = esc(t.alt_home),
        alt_phone = esc(t.alt_phone),
        app_h = esc(t.app_h),
        app_intro = esc(t.app_intro),
        shot_plan = esc(t.shot_plan),
        shot_devices = esc(t.shot_devices),
        devices_h = esc(t.devices_h),
        devices_intro = esc(t.devices_intro),
        search_ph = esc(t.search_ph),
        none = esc(t.none),
        none_link = esc(t.none_link),
        local_only = esc(t.local_only),
        js = JS.replace("FOUND", t.found),
        legend_doc = esc(t.legend_doc),
        legend_hw = esc(t.legend_hw),
        validate_h = esc(t.validate_h),
        validate = esc(t.validate),
        validate_link = esc(t.validate_link),
        validate_href = t.validate_href,
        footer = esc(t.footer),
    )
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let p = e?.path();
        if p.is_file() {
            std::fs::copy(&p, to.join(p.file_name().expect("file name")))?;
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let a = Args::parse();
    std::fs::create_dir_all(a.out.join("de"))?;
    copy_dir(&a.assets, &a.out.join("assets"))?;
    std::fs::write(a.out.join("index.html"), page(&EN, &a.demo, "assets"))?;
    std::fs::write(a.out.join("de/index.html"), page(&DE, &a.demo, "../assets"))?;
    println!("site written to {}", a.out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_languages_link_each_other_and_list_devices() {
        let en = page(&EN, "https://demo.example/", "assets");
        let de = page(&DE, "https://demo.example/", "../assets");
        assert!(en.contains(r#"href="de/""#) && de.contains(r#"href="../""#));
        assert!(en.contains("Open the live demo") && de.contains("Live-Demo öffnen"));
        assert!(en.matches("<li data-s=").count() > 300);
        assert!(en.contains(r#"id="q""#) && de.contains("Nur lokal"));
        assert!(!en.contains("ASSETS"));
        assert_eq!(category(&["pv".into(), "battery".into()]), 3);
        assert_eq!(category(&["wallbox".into(), "pv".into()]), 0);
    }
}
