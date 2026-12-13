#![allow(dead_code)]
#[path = "../../../src/install/config.rs"]
pub mod config;
pub mod storage {
    pub use std::fs::{read, rename, write, create_dir_all};
    pub fn is_file(path: impl AsRef<std::path::Path>) -> bool { path.as_ref().is_file() }
}
#[path = "../../../src/install/ini.rs"]
pub mod ini;
#[path = "../../../src/install/save.rs"]
pub mod save;
#[path = "../../../src/playback/text.rs"]
pub mod text;
#[path = "../../../src/ui/saveload.rs"]
mod saveload;
#[path = "../../../src/ui/paths.rs"]
mod paths;
mod ui { pub use crate::options; pub mod backlog { pub enum Flow { Horizontal, Vertical } } }
mod playback { pub use crate::text; }
mod install {
    pub use crate::{config, ini, save, storage};
    // The only platform service needed by saveload is this wall-clock value.
    pub mod clock {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct Civil {
            pub year: i32, pub month: u32, pub day: u32, pub weekday: u32,
            pub hour: u32, pub minute: u32, pub second: u32,
        }
    }
}
#[path = "../../../src/ui/cross_options.rs"]
mod cross_options;
#[path = "../../../src/ui/options.rs"]
pub mod options;
#[path = "../../../src/ui/routemap.rs"]
mod routemap;
#[path = "../../../src/ui/replay.rs"]
mod replay;

fn script_pack(root: &std::path::Path, key: &days_gpk::Key) -> Result<days_gpk::Archive,Box<dyn std::error::Error>> {
    let path = root.join("Packs/Script.GPK");
    match days_gpk::Archive::open(&path,key) {
        Ok(a) => Ok(a),
        Err(days_gpk::Error::NotGpk(_)) => {
            let raw = std::fs::read(root.join("CrossDays.packkey"))?;
            let wrapper: [u8;48] = raw.as_slice().try_into()?;
            Ok(days_gpk::Archive::from_file_wrapped(path.clone(),std::fs::File::open(path)?,key,wrapper)?)
        }
        Err(e) => Err(e.into()),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    use days_ui::{atlas, Cmap, Image};
    use options::{Act, Dir, Display, Som, Tab};
    let root = std::path::PathBuf::from(std::env::args().nth(1).ok_or("game directory required")?);
    let output =
        std::path::PathBuf::from(std::env::args().nth(2).ok_or("output directory required")?);
    std::fs::create_dir_all(&output)?;
    if std::env::args().any(|a| a == "--check-save-compat") {
        use days_save::slot::Format;
        let native = std::fs::read(root.join("Save/SaveFile004.DAT"))?;
        let vita = std::fs::read(root.join("Save/SaveFile005.DAT"))?;
        let exe = days_save::Slot::parse(&native)?;
        let source = days_save::Slot::parse(&vita)?;
        assert!(exe.choices.is_empty(), "native reference unexpectedly has choice records");
        assert_eq!(exe.to_bytes_for(Format::CrossDays), native, "native reference must roundtrip exactly");
        let fixed = source.to_bytes_for(Format::CrossDays);
        let restored = days_save::Slot::parse(&fixed)?;
        assert_eq!(restored.script, source.script);
        assert_eq!(restored.version, source.version);
        assert_eq!(restored.store, source.store);
        assert_eq!(restored.marks, source.marks);
        assert!(restored.choices.is_empty());
        // Write only to the diagnostic output; never replace the user's slot.
        std::fs::write(output.join("SaveFile005.DAT"), &fixed)?;
        std::fs::write(output.join("SaveFile005.daysengine"), source.to_bytes())?;
        println!("native 04 roundtrips exactly; fixed 05: {} -> {} bytes, {} unsupported choice records moved to companion; position, variables and {} marks unchanged", vita.len(), fixed.len(), source.choices.len(), source.marks.len());
        return Ok(());
    }
    let key = days_gpk::Key::from_executable(&root.join("CrossDays.exe"))?;
    let pack = days_gpk::Archive::open(root.join("Packs/System.GPK"), &key)?;
    let dll = std::fs::read(root.join("SystemMenu.dll"))?;
    if std::env::args().any(|a| a == "--check-script-wrapper") {
        let wrapped = script_pack(&root,&key)?;
        // Index/footer captured through the original Windows DLL's ReadFile;
        // payload stays unchanged, as in the actual normal entry-read path.
        let plain = days_gpk::Archive::open(output.join("Script.decrypted.gpk"),&key)?;
        assert_eq!(wrapped.entries().len(),plain.entries().len());
        let mut parse_errors = Vec::new();
        for entry in wrapped.entries() {
            let bytes = wrapped.read(entry)?;
            let reference = plain.read_named(&entry.name).ok_or("missing reference script")??;
            assert_eq!(bytes,reference,"runtime byte comparison: {}",entry.name);
            if entry.name.to_ascii_lowercase().ends_with(".ors") {
                if let Err(e) = days_script::Script::parse(&entry.name,&bytes) {
                    std::fs::write(output.join("script-parse-failure.bin"),&bytes)?;
                    parse_errors.push(format!("{}: {e}",entry.name));
                }
            }
        }
        if !parse_errors.is_empty() {return Err(format!("script parse errors: {parse_errors:?}").into());}
        println!("{} scripts: wrapped native reads match original PackDecryptor reads; ordinary GPK path also PASS",wrapped.entries().len());
        return Ok(());
    }
    if std::env::args().any(|a| a == "--check-replay") {
        let read = |suffix: &str| pack.read_named(&format!("Replay/Replay{suffix}")).ok_or("missing replay asset").and_then(|r| r.map_err(|_| "bad replay asset"));
        let map = Cmap::parse(&read("_Wide.cmap")?)?;
        let chip = Image::decode_png(&read("_Chip.png")?)?;
        let a = atlas::find(&dll,map.all_bounds(),(chip.width,chip.height))?;
        let scenes = replay::Scenes::recover(&dll)?;
        assert_eq!(map.region_count(),16);
        assert_eq!(scenes.iter().count(), 30);
        let title_base = Image::decode_png(&pack.read_named("Title/TitleBase.png").ok_or("missing title backdrop")??)?;
        for path in ["Title/TitleBase.png", "Exit/Popup_Title.png", "System/SysBase.png"] {
            let png = pack.read_named(path).ok_or("missing art")??;
            std::fs::write(output.join(path.replace('/', "_")), png)?;
        }
        let locked_flags = days_save::FlagStore::default();
        let mut flags = days_save::FlagStore::default();
        for s in scenes.iter() { flags.set_flag(&s.flag,true); }
        let slots: Vec<_> = a.widgets.iter().skip(7).map(|w|w.dst).collect();
        for page in 0..4 {
            let sheet=Image::decode_png(&pack.read_named(&replay::thumbnail_sheet(page).trim_start_matches("System/")).ok_or("missing thumbnail sheet")??)?;
            let thumbs=replay::Thumbnails::recover(&dll,&slots,(sheet.width,sheet.height))?;
            assert_eq!(thumbs.len(),9);
            let art = Image::decode_png(&read(".png")?)?;
            let mut base = Image::black(art.width, art.height);
            base.blit_scaled(&title_base, (0, 0, title_base.width, title_base.height), (0, 0, art.width, art.height));
            base.blit_scaled(&art, (0, 0, art.width, art.height), (0, 0, art.width, art.height));
            for w in 0..16 {
                let rect=map.bounds((w+1) as u8).unwrap();
                assert_eq!(map.region_at(rect.x+rect.width/2,rect.y+rect.height/2), (w+1) as u8);
                let enabled=replay::cross_enabled(&scenes,page,w,&flags);
                if let replay::Act::Play {scene} = replay::cross_action(page,w) { assert_eq!(scene,page*9+w-7); }
                if enabled { for dir in [Dir::Up,Dir::Down,Dir::Left,Dir::Right] {
                    let next=replay::cross_navigate(&a,Some(w),dir,|w|replay::cross_enabled(&scenes,page,w,&flags)).unwrap();
                    assert!(replay::cross_enabled(&scenes,page,next,&flags));
                }}
                let extra = replay::cross_extra(page, w, false);
                assert_eq!(extra, (w == page).then_some(w));
                if let Some(extra) = extra {
                    let sprite=atlas::record_at(&dll,a.offset-8*24,extra).unwrap();
                    assert_eq!(sprite.dst,a.widgets[w].dst);
                    base.blit_scaled(&chip,(sprite.src_x,sprite.src_y,sprite.dst.width,sprite.dst.height),(sprite.dst.x as i64,sprite.dst.y as i64,sprite.dst.width,sprite.dst.height));
                }
                let placeholder = replay::cross_placeholder(&scenes, page, w, &locked_flags);
                assert_eq!(placeholder, w >= 7 && (page < 3 || w <= 9));
                assert!(!replay::cross_placeholder(&scenes, page, w, &flags));
                if placeholder {
                    let sprite = a.widgets[w];
                    base.blit_scaled(&chip, (sprite.src_x, sprite.src_y, sprite.dst.width, sprite.dst.height), (sprite.dst.x as i64, sprite.dst.y as i64, sprite.dst.width, sprite.dst.height));
                }
                if w>=7 && enabled {
                    let sprite=thumbs.sprite(w-7,false).unwrap();
                    assert_eq!(sprite.dst,slots[w-7]);
                    assert!(sprite.src_x+sprite.dst.width<=sheet.width && sprite.src_y+sprite.dst.height<=sheet.height);
                }
            }
            let file=std::fs::File::create(output.join(format!("replay-page-{}.png",page+1)))?;
            let mut encoder=png::Encoder::new(file,base.width,base.height); encoder.set_color(png::ColorType::Rgba); encoder.set_depth(png::BitDepth::Eight); encoder.write_header()?.write_image_data(&base.rgba)?;
            println!("Cross Replay page {}: hit targets, actions, unlocks, navigation and sprites PASS",page+1);
        }
        let stem=paths::Paths::from_module(&dll).backlog_stem(ui::backlog::Flow::Horizontal).unwrap();
        assert!(stem.starts_with("System/"));
        for suffix in [".png","_Chip.png",".cmap","_Wide.cmap"] {
            let name=format!("{}{suffix}",stem.trim_start_matches("System/"));
            assert!(pack.read_named(&name).unwrap().is_ok(),"runtime System pack path {stem}{suffix}");
        }
        println!("Backlog runtime pack prefix and all screen resources PASS");
        return Ok(());
    }
    if std::env::args().any(|a| a == "--audit-route") {
        let dll = std::fs::read(root.join("RouteProc.dll"))?;
        let m = days_route::Machine::recover(&dll)?;
        let routes = days_route::Routes::recover(&dll)?;
        assert_eq!(m.route_key(), "ROOT");
        // Reproduce the reported chapter-one wrap with the real DLL, carrying
        // the same variable store between dispatches as Progress does.
        #[derive(Default)]
        struct Run(std::collections::HashMap<String,i32>);
        impl days_route::Context for Run {
            fn choice(&self)->i32 { -2 }
            fn int(&self,n:&str)->i32 { *self.0.get(n).unwrap_or(&0) }
            fn flag(&self,_:&str)->bool { false }
            fn global_flag(&self,_:&str)->bool { false }
            fn threshold(&self,_:&str)->bool { false }
        }
        let mut run=Run::default();
        run.0.insert(m.route_key().into(),0);
        run.0.insert("SCENE".into(),119);
        for (expected_route,expected_scene,expected_script) in [
            (2,0,"02/02-0Z-Q03"),(2,2,"02/02-0Z-T00")
        ] {
            use days_route::Context;
            let (acts,next)=m.next(run.int(m.route_key()) as usize,run.int("SCENE") as u16,&run).unwrap();
            for a in acts { if let days_route::Act::SetInt(n,v)=a {run.0.insert(n,v);} }
            let days_route::Next::Named{names,scene}=next else {panic!("expected named script")};
            run.0.insert("SCENE".into(),scene as i32);
            println!("chapter transition ROOT {} SCENE {scene}: {}",run.int(m.route_key()),names[0]);
            assert_eq!(run.int(m.route_key()),expected_route);
            assert_eq!(scene,expected_scene);
            assert_eq!(names[0],expected_script);
        }
        assert_eq!(m.chapter(0),Some(1));
        assert_eq!(m.chapter(2),Some(2));
        fn audit(s: &days_route::Step<days_route::Next>, errors: &mut Vec<String>) {
            match s { days_route::Step::Unrecovered(e) => errors.push(e.clone()),
                days_route::Step::If {then, els,..} => {audit(then,errors);audit(els,errors);},
                days_route::Step::Do {next: days_route::Next::Nothing, ..} => errors.push("no script output".into()), _=>{} }
        }
        let mut bad = 0; let mut total = 0;
        for route in 0..routes.len() { for scene in 0..routes.route(route).map_or(0, |r| r.len()) {
            total += 1; let mut errors=Vec::new();
            if let Some(step) = m.step(route,scene as u16) { audit(&step,&mut errors); } else {errors.push("no handler".into());}
            if !errors.is_empty() {bad+=1; if bad<=40 {println!("{route}:{scene} {errors:?}");}}
        }}
        println!("route audit: {total} scenes, {bad} unrecovered; {} story points",m.stories().count());
        println!("first transition {:?}",m.step(0,0));
        assert_eq!(bad, 0, "every real scene must have a recovered decision tree");
        let scripts=script_pack(&root,&key)?;
        fn targets(s: &days_route::Step<days_route::Next>, scripts: &days_gpk::Archive) {
            match s {
                days_route::Step::If {then,els,..} => {targets(then,scripts);targets(els,scripts);},
                days_route::Step::Do {next: days_route::Next::Named {names,..},..} => for n in names {
                    assert!(scripts.entries().iter().any(|e| e.name.to_ascii_lowercase().contains(&n.to_ascii_lowercase())),"emitted script is missing from Script.GPK: {n}");
                }, _=>{}
            }
        }
        for route in 0..routes.len() { for scene in 0..routes.route(route).map_or(0, |r| r.len()) {targets(&m.step(route,scene as u16).unwrap(),&scripts);} }
        println!("all emitted script names resolve in the installed Script.GPK");
        assert_eq!(paths::Paths::from_module(&std::fs::read(root.join("SystemMenu.dll"))?).backlog_stem(ui::backlog::Flow::Horizontal),Some("System/BackLog/BackLog"));
        for (episode,cells) in routemap::CROSS_CELLS.into_iter().enumerate() {
            assert_eq!(routemap::cross_action(cells,1),routemap::Act::NextEpisode);
            assert_eq!(routemap::cross_action(cells,2),routemap::Act::Close);
            assert_eq!(routemap::cross_enabled(episode,1,cells),episode<3);
            assert_eq!(routemap::cross_action(cells,cells+2),routemap::Act::Cell(cells-1));
        }
        return Ok(());
    }
    if std::env::args().any(|a| a == "--export-bar") {
        for stem in ["Replay/Replay", "BackLog/BackLog"] {
            for suffix in [".png", "_Chip.png"] { if let Some(Ok(bytes)) = pack.read_named(&format!("{stem}{suffix}")) {
                std::fs::write(output.join(format!("{}{suffix}",stem.replace('/',"_"))), bytes)?;
            }}
            let bytes=pack.read_named(&format!("{stem}_Wide.cmap")).or_else(|| pack.read_named(&format!("{stem}.cmap"))).ok_or("no map")??;
            let map=Cmap::parse(&bytes)?;
            let chip=Image::decode_png(&pack.read_named(&format!("{stem}_Chip.png")).ok_or("no chip")??)?;
            let a=atlas::find(&dll,map.all_bounds(),(chip.width,chip.height))?;
            println!("{stem} regions {} offset {:#x} segments {:?}",map.region_count(),a.offset,a.segments);
            println!("bounds {:?}", map.all_bounds());
            for i in 0..75 {println!("{i}: {:?}",atlas::record_at(&dll,a.offset,i));}
            if stem.starts_with("Replay") { for e in pack.entries().iter().filter(|e| e.name.to_ascii_lowercase().contains("replay_thm")) { std::fs::write(output.join(e.name.replace('/',"_")),pack.read(e)?)?; } }
        }
        return Ok(());
    }
    if std::env::args().any(|a| a == "--inspect-route") {
        for e in pack.entries().iter().filter(|e| e.name.to_ascii_lowercase().contains("routemap") && e.name.to_ascii_lowercase().ends_with(".cmap")) {
            let data = pack.read(e)?;
            let map = Cmap::parse(&data)?;
            println!("{}: {} regions bounds={:?}", e.name, map.region_count(), map.all_bounds());
            if e.name.to_ascii_lowercase().ends_with("_wide.cmap") {
                let stem = e.name[..e.name.len()-10].to_string();
                if let (Some(Ok(chip_bytes)), Ok(dll)) = (pack.read_named(&format!("{stem}_Chip.png")), std::fs::read(root.join("SystemMenu.dll"))) {
                    let chip = Image::decode_png(&chip_bytes)?;
                    if let Ok(atlas) = atlas::find(&dll, map.all_bounds(), (chip.width, chip.height)) {
                        println!("  atlas offset={:#x} segments={:?} matched={}", atlas.offset, atlas.segments, atlas.matched);
                        for i in 0..42 { println!("  rec {i}: {:?}", atlas::record_at(&dll, atlas.offset, i)); }
                    }
                }
            }
        }
        return Ok(());
    }
    if std::env::args().any(|a| a == "--inspect-exports") {
        let route = std::fs::read(root.join("RouteProc.dll"))?;
        let image = days_route::pe::Image::parse(&route)?;
        for (name, at) in image.exports.iter().filter(|(n, _)| n.contains("Script") || n.contains("Story") || n.contains("Version")) { println!("{name} {at:#x}"); }
        return Ok(());
    }
    if std::env::args().any(|a| a == "--inspect-backlog") {
        for e in pack.entries().iter().filter(|e| e.name.to_ascii_lowercase().contains("back") || e.name.to_ascii_lowercase().contains("log")) {
            println!("{} {}", e.name, e.decoded_len());
        }
        return Ok(());
    }
    if std::env::args().any(|a| a == "--list-ui") {
        for e in pack.entries().iter().filter(|e| {
            let n = e.name.to_ascii_lowercase();
            n.contains("backlog") || n.contains("routemap") || n.contains("replay") || n.contains("bar") || n.contains("control") || n.contains("cross")
        }) { println!("{} {}", e.name, e.decoded_len()); }
        return Ok(());
    }
    if std::env::args().any(|a| a == "--inspect-save") {
        for e in pack.entries().iter().filter(|e| e.name.to_ascii_lowercase().contains("saveload")) {
            println!("{} {}", e.name, e.decoded_len());
            if e.name.to_ascii_lowercase().ends_with(".png") { std::fs::write(output.join(e.name.replace('/', "_")), pack.read(e)?)?; }
        }
        let map = Cmap::parse(&pack.read_named("SaveLoad/SaveLoad_Wide.cmap").unwrap()?)?;
        let chip = Image::decode_png(&pack.read_named("SaveLoad/SaveLoad_Chip.png").unwrap()?)?;
        let a = atlas::find(&dll, map.all_bounds(), (chip.width, chip.height))?;
        println!("{a:#?}");
        for i in 0..70 { println!("record {i}: {:?}", atlas::record_at(&dll, a.offset, i)); }
        println!("BOUNDS {:?}", map.all_bounds());
        return Ok(());
    }
    let mut config = config::Config::load(&root.join("Config.DAT"));
    let display = Display::default();
    let som = Som::default();
    for (stem, tab, count) in [
        ("Option/Option", Tab::Def, 50),
        ("Option/SomCon", Tab::SomCon, 17),
    ] {
        let read = |suffix: &str| pack.read_named(&format!("{stem}{suffix}")).unwrap();
        let chip = Image::decode_png(&read("_Chip.png")?)?;
        let map = Cmap::parse(&read("_Wide.cmap")?)?;
        let mut atlas = atlas::find(&dll, map.all_bounds(), (chip.width, chip.height))?;
        atlas.extras = if count == 50 { 50..62 } else { 15..29 }
            .map_while(|i| atlas::record_at(&dll, atlas.offset, i))
            .collect();
        assert_eq!(map.region_count(), count);
        for i in 0..count {
            let rect = map.bounds((i + 1) as u8).unwrap();
            assert_eq!(
                map.region_at(rect.x + rect.width / 2, rect.y + rect.height / 2) as usize,
                i + 1
            );
            if count == 50 {
                assert!(cross_options::enabled(tab, i, som));
                for wide in [false, true] {
                    for full_screen in [false, true] {
                        let act = cross_options::action(tab, i, Display { wide, full_screen });
                        if !matches!(act, Act::None) {
                            options::apply(&mut config, act);
                        }
                    }
                }
                if i >= 20 {
                    let channel = [
                        config::Channel::Bgm,
                        config::Channel::Se,
                        config::Channel::Voice,
                    ][(i - 20) / 10];
                    assert_eq!(config.volume(channel), ((i - 20) % 10 + 1) as i32);
                }
            }
        }
        // Every enabled controller target must remain on an enabled target.
        for i in 0..count {
            if cross_options::enabled(tab, i, som) {
                for dir in [Dir::Up, Dir::Down, Dir::Left, Dir::Right] {
                    assert!(cross_options::enabled(
                        tab,
                        cross_options::navigate(&atlas, tab, Some(i), dir, som).unwrap(),
                        som
                    ));
                }
            }
        }
        for channel in [
            config::Channel::Bgm,
            config::Channel::Se,
            config::Channel::Voice,
        ] {
            config.set_volume(channel, 5);
        }
        let mut base = Image::decode_png(&read(".png")?)?;
        for w in cross_options::sprites(&atlas, tab, &config, display, som) {
            assert!(w.src_x + w.dst.width <= chip.width && w.src_y + w.dst.height <= chip.height);
            base.blit_scaled(
                &chip,
                (w.src_x, w.src_y, w.dst.width, w.dst.height),
                (w.dst.x as i64, w.dst.y as i64, w.dst.width, w.dst.height),
            );
        }
        let file = std::fs::File::create(output.join(format!(
            "{}.png",
            if count == 50 {
                "option-preview"
            } else {
                "somcon-preview"
            }
        )))?;
        let mut encoder = png::Encoder::new(file, base.width, base.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header()?.write_image_data(&base.rgba)?;
        println!("{stem}: {count} region centers, action mapping, directional targets and sprite bounds PASS");
    }
    Ok(())
}
