#[path = "../../../src/ui/save_prompt_assets.rs"]
mod save_prompt_assets;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let root = std::path::PathBuf::from(args.next().ok_or("game directory required")?);
    let exe = root.join(args.next().ok_or("executable name required")?);
    let dll = root.join(args.next().ok_or("menu DLL name required")?);
    let key = days_gpk::Key::from_executable(&exe)?;
    let archive = days_gpk::Archive::open(root.join("Packs/System.GPK"), &key)?;
    for e in archive.entries().iter().filter(|e| e.name.to_ascii_lowercase().contains("routemap") || e.name.to_ascii_lowercase().contains("pop_save_feel")) { println!("{} {}", e.name, e.decoded_len()); if e.name.to_ascii_lowercase().ends_with(".png") { let dir = std::path::Path::new("analysis/shiny-ui-assets"); std::fs::create_dir_all(dir)?; std::fs::write(dir.join(e.name.replace("/", "_")), archive.read(e)?)?; } }
    let local = |path: &str| path.strip_prefix("System/").unwrap().to_string();
    let stem = save_prompt_assets::stem(|path| archive.find(&local(path)).is_some())
        .ok_or("no complete chapter save popup set")?;
    let read = |suffix: &str| archive.read_named(&local(&format!("{stem}{suffix}")))
        .ok_or("missing asset")?.map_err(Box::<dyn std::error::Error>::from);
    let base = days_ui::Image::decode_png(&read(".png")?)?;
    std::fs::write("save-prompt-base.png", read(".png")?)?;
    let chip = days_ui::Image::decode_png(&read("_CHIP.png")?)?;
    let native = days_ui::Cmap::parse(&read("_Wide.cmap").or_else(|_| read(".cmap"))?)?;
    let atlas = days_ui::atlas::find(&std::fs::read(&dll)?, native.all_bounds(), (chip.width, chip.height))?;
    println!("{stem}: base {}x{}, chip {}x{}, map {}x{}, {} widgets recovered",
        base.width, base.height, chip.width, chip.height, native.width(), native.height(), atlas.widgets.len());
    println!("popup atlas {atlas:#?}");
    let module = std::fs::read(&dll)?;
    for i in 0..32 { println!("popup record {i}: {:?}", days_ui::atlas::record_at(&module, atlas.offset, i)); }
    let read_map = |name: &str| -> Result<_, Box<dyn std::error::Error>> { Ok(days_ui::Cmap::parse(&archive.read_named(name).unwrap()?)?) };
    for name in ["RouteMap/RouteMap_Wide.cmap", "RouteMap/RouteMap.cmap"] {
        let map = read_map(name)?;
        println!("map {name} {}x{} bounds {:?}",map.width(),map.height(),map.all_bounds());
        for sheet in ["RouteMap/RouteMap_Chip.png", "RouteMap/RouteMapMenu_Chip.png"] {
            let img = days_ui::Image::decode_png(&archive.read_named(sheet).unwrap()?)?;
            println!("atlas {sheet}: {:#?}",days_ui::atlas::find(&module,map.all_bounds(),(img.width,img.height)));
        }
    }
    Ok(())
}

