use super::{SaveData, menu::SlotLabel, script};
use anyhow::{Context, Result, ensure};
use miniz_oxide::inflate::decompress_to_vec_zlib_with_limit;
use std::path::Path;

fn block<'a>(bytes: &'a [u8], max: usize) -> Result<(String, &'a [u8])> {
    let (head, bytes) = bytes
        .split_at_checked(8)
        .context("truncated SD2005 save header")?;
    let size = u32::from_le_bytes(head[..4].try_into()?) as usize;
    let packed = u32::from_le_bytes(head[4..].try_into()?) as usize;
    ensure!(size <= max && size % 2 == 0, "invalid SD2005 save size");
    let (payload, rest) = bytes
        .split_at_checked(packed)
        .context("truncated SD2005 save block")?;
    let raw = decompress_to_vec_zlib_with_limit(payload, size)
        .map_err(|e| anyhow::anyhow!("SD2005 save inflation: {e:?}"))?;
    ensure!(
        raw.len() == size && raw.starts_with(&[0xff, 0xfe]),
        "invalid SD2005 save XML"
    );
    let utf16 = raw[2..]
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect::<Vec<_>>();
    Ok((String::from_utf16(&utf16)?, rest))
}

pub(super) fn label(path: &Path) -> Result<SlotLabel> {
    let bytes = std::fs::read(path)?;
    let bytes = bytes
        .strip_prefix(b"GESEFLAG")
        .context("missing SD2005 save magic")?;
    let (info, _) = block(bytes, 64 * 1024)?;
    parse_label(&info)
}

fn parse_label(info: &str) -> Result<SlotLabel> {
    let info = roxmltree::Document::parse(info)?;
    ensure!(
        info.root_element().has_tag_name("INFO"),
        "missing SD2005 save INFO"
    );
    let comment = info
        .root_element()
        .children()
        .find(|n| n.has_tag_name("COMMENT"))
        .and_then(|n| n.text())
        .unwrap_or_default()
        .to_owned();
    let date = info
        .root_element()
        .children()
        .find(|n| n.has_tag_name("SAVETIME"))
        .map(|node| {
            let n = |key| {
                node.attribute(key)
                    .and_then(|v| v.parse::<u32>().ok())
                    .unwrap_or_default()
            };
            format!(
                "{:04}/{:02}/{:02} {:02}:{:02}",
                n("Year"),
                n("Month"),
                n("Day"),
                n("Hour"),
                n("Minute")
            )
        })
        .unwrap_or_default();
    Ok(SlotLabel { date, comment })
}

pub(super) fn read(path: &Path) -> Result<(SlotLabel, SaveData, Vec<SaveData>)> {
    let bytes = std::fs::read(path)?;
    let bytes = bytes
        .strip_prefix(b"GESEFLAG")
        .context("missing SD2005 save magic")?;
    let (info, rest) = block(bytes, 64 * 1024)?;
    let (local, _) = block(rest, 8 * 1024 * 1024)?;
    let label = parse_label(&info)?;
    let local = roxmltree::Document::parse(&local)?;
    ensure!(
        local.root_element().has_tag_name("LOCAL"),
        "missing SD2005 save LOCAL"
    );
    let mut state = script::State::default();
    let mut at_entry = state.clone();
    let mut history = Vec::new();
    let mut scene = String::new();
    let mut frame = 0u64;
    let mut chosen = None;
    for event in local
        .root_element()
        .children()
        .filter(|n| n.has_tag_name("VariantArray"))
    {
        let mut args = event.children().filter(|n| n.has_tag_name("Variant"));
        match event.attribute("LogType") {
            Some("4") => {
                if !scene.is_empty() {
                    history.push(SaveData {
                        scene: std::mem::take(&mut scene),
                        state: at_entry.clone(),
                        frame,
                        chosen: chosen.take(),
                    });
                }
                scene = script::route(
                    args.next()
                        .and_then(|n| n.text())
                        .context("missing saved scene")?,
                )?;
                at_entry = state.clone();
                frame = 0;
            }
            Some("6") => {
                while let Some(key) = args.next().and_then(|node| node.text()) {
                    let Some(value) = args.next() else {
                        break;
                    };
                    if key.eq_ignore_ascii_case("SELECTED_ROUTE") {
                        chosen = script::route(value.text().unwrap_or_default()).ok();
                        continue;
                    }
                    let key = key.to_ascii_uppercase();
                    let text = value.text().unwrap_or_default();
                    state.flags.remove(&key);
                    let prefix = format!("${key}:");
                    state.flags.retain(|name, _| !name.starts_with(&prefix));
                    if key == "RESULT" {
                        state.result = if value.attribute("Type") == Some("STR") {
                            text.trim_start_matches('@').into()
                        } else {
                            String::new()
                        };
                        continue;
                    }
                    match value.attribute("Type") {
                        Some("INT") => {
                            state.flags.insert(key, text.parse()?);
                        }
                        Some("STR") => {
                            state.flags.insert(format!("{prefix}{text}"), 1);
                        }
                        _ => {}
                    }
                }
            }
            Some("96") => {
                frame = frame.saturating_add(
                    args.next()
                        .and_then(|n| n.text())
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(0),
                );
            }
            _ => {}
        }
    }
    ensure!(!scene.is_empty(), "SD2005 save has no script entry");
    Ok((
        label,
        SaveData {
            scene,
            state: at_entry,
            frame,
            chosen,
        },
        history,
    ))
}
