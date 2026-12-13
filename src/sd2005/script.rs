//! Frame-cursor commands used by the School Days 2005 opening.
use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Art {
    Image,
    Cgs,
    Movie,
    Solid,
}

#[derive(Debug)]
pub(super) enum Command {
    Create {
        id: String,
        art: Art,
        size: (u32, u32),
        path: String,
    },
    Erase(String),
    Position(String, f32, f32, u64),
    Zoom(String, f32, u64),
    Colour(String, u32, u64),
    Voice(String),
    LipSync(String),
    Music {
        slot: u8,
        name: String,
        gain: f32,
    },
    StopMusic(u8),
    Feeling {
        from: i64,
        to: i64,
    },
    FilmLayout {
        width: u32,
        height: u32,
        center_x: u32,
        center_y: u32,
    },
    SystemMenu(bool),
}

pub(super) struct Caption {
    pub start: u64,
    pub end: u64,
    pub lines: Vec<String>,
    pub append: bool,
}

pub(super) struct Scene {
    pub actions: Vec<(u64, Command)>,
    pub captions: Vec<Caption>,
    pub end: u64,
    pub next: String,
    pub choice: Option<Choice>,
    pub terminal: bool,
}

#[derive(Default, Clone)]
pub(super) struct State {
    pub flags: BTreeMap<String, i64>,
    pub result: String,
}

#[derive(Default)]
pub(super) struct Choice {
    pub start: u64,
    pub end: u64,
    pub routes: Vec<(String, String)>,
    pub timeout: Option<String>,
}

pub(super) const FPS: u64 = 24;

fn frames(stamp: &str) -> Result<u64> {
    let stamp = stamp.strip_prefix('@').unwrap_or(stamp);
    if !stamp.contains(':') {
        let seconds = stamp.parse::<f64>()?;
        ensure!(
            seconds.is_finite() && seconds >= 0.0,
            "invalid SD2005 timecode {stamp}"
        );
        return Ok((seconds * FPS as f64).round() as u64);
    }
    let parts: Vec<_> = stamp.split(':').collect();
    match parts.as_slice() {
        [minutes, seconds] => {
            if seconds.contains('.') {
                let minutes = minutes.parse::<u64>()?;
                let seconds = seconds.parse::<f64>()?;
                ensure!(
                    seconds.is_finite() && seconds < 60.0,
                    "invalid SD2005 timecode {stamp}"
                );
                Ok(((minutes as f64 * 60.0 + seconds) * FPS as f64).round() as u64)
            } else {
                Ok(minutes.parse::<u64>()? * FPS + seconds.parse::<u64>()?)
            }
        }
        [minutes, seconds, frames] => {
            let minutes = minutes.parse::<u64>()?;
            let seconds = seconds.parse::<u64>()?;
            let frames = frames.parse::<u64>()?;
            Ok((minutes * 60 + seconds) * FPS + frames)
        }
        _ => bail!("invalid SD2005 timecode {stamp}"),
    }
}

pub(super) fn route(name: &str) -> Result<String> {
    let target = name
        .strip_prefix('@')
        .context("unsupported local SD2005 jump")?;
    ensure!(
        !target.is_empty()
            && target
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "invalid SD2005 scene name"
    );
    Ok(target.to_owned())
}

impl Scene {
    pub fn parse(bytes: &[u8], state: &mut State) -> Result<Self> {
        Self::parse_with(bytes, state, &|_| None)
    }

    pub fn parse_with(
        bytes: &[u8],
        state: &mut State,
        load: &dyn Fn(&str) -> Option<Vec<u8>>,
    ) -> Result<Self> {
        let xml = days_script::decode_text(bytes)?;
        let doc = roxmltree::Document::parse(xml.trim_start_matches('\u{feff}'))?;
        let root = doc.root_element();
        ensure!(root.has_tag_name("SCRIPT"), "missing SD2005 script root");
        let mut resources = BTreeMap::new();
        if let Some(resource) = root.children().find(|n| n.has_tag_name("RESOURCE")) {
            for node in resource.children().filter(|n| n.has_tag_name("SCRRES")) {
                let id: i32 = node
                    .attribute("no")
                    .context("missing resource number")?
                    .parse()?;
                let mut strings = node
                    .children()
                    .filter(|n| n.has_tag_name("STR"))
                    .map(|n| n.text().unwrap_or_default());
                let speaker = strings.next().unwrap_or_default();
                let full = strings.next().unwrap_or_default();
                let mut lines = Vec::new();
                if !speaker.is_empty() {
                    lines.push(speaker.to_owned());
                }
                let body: Vec<_> = strings
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                if body.is_empty() && !full.is_empty() {
                    lines.push(full.to_owned());
                }
                lines.extend(body);
                resources.insert(id, lines);
            }
        }

        let code = root
            .children()
            .find(|n| n.has_tag_name("CODE"))
            .context("missing SD2005 CODE")?;
        let mut scene = Scene {
            actions: Vec::new(),
            captions: Vec::new(),
            end: 0,
            next: String::new(),
            choice: None,
            terminal: false,
        };
        let (mut base, mut cursor) = (0, 0);
        let fallback = root
            .children()
            .find(|n| n.has_tag_name("RESOURCE"))
            .and_then(|n| n.children().find(|x| x.has_tag_name("SCRRES")))
            .and_then(|n| n.attribute("no"))
            .unwrap_or("-1")
            .parse::<i32>()
            .unwrap_or(-1);
        let mut terminated = false;
        for node in code.children().filter(roxmltree::Node::is_element) {
            visit(
                node,
                state,
                &mut scene,
                &mut base,
                &mut cursor,
                &mut terminated,
                &resources,
                fallback,
                load,
                0,
            )?;
            if terminated {
                break;
            }
        }
        scene.end = scene.end.max(cursor);
        scene.captions.sort_by_key(|caption| caption.start);
        ensure!(
            (!scene.next.is_empty() || scene.choice.is_some() || scene.terminal),
            "unfinished SD2005 scene"
        );
        if scene
            .choice
            .as_ref()
            .is_some_and(|choice| choice.routes.is_empty())
        {
            scene.choice = None;
        } else if let Some(choice) = &scene.choice {
            if choice.end == 0 {
                scene.end = scene.end.max(choice.start + 1);
            }
        }
        Ok(scene)
    }
}

fn visit<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    state: &mut State,
    scene: &mut Scene,
    base: &mut u64,
    cursor: &mut u64,
    terminated: &mut bool,
    resources: &BTreeMap<i32, Vec<String>>,
    fallback: i32,
    load: &dyn Fn(&str) -> Option<Vec<u8>>,
    depth: usize,
) -> Result<()> {
    if *terminated {
        return Ok(());
    }
    let args: Vec<_> = node
        .children()
        .filter(roxmltree::Node::is_element)
        .map(|n| n.text().unwrap_or_default().trim())
        .collect();
    let arg = |index: usize| args.get(index).copied().context("missing SD2005 argument");
    if node.has_tag_name("IF") {
        let children: Vec<_> = node.children().filter(|n| n.is_element()).collect();
        let mut matched = false;
        let mut has_else = false;
        for (i, child) in children.iter().enumerate() {
            if child.has_tag_name("CASE") {
                let Some(action) = children.get(i + 1).copied() else {
                    continue;
                };
                if action.has_tag_name("THEN") && condition(*child, state)? {
                    visit(
                        action, state, scene, base, cursor, terminated, resources, fallback, load,
                        depth,
                    )?;
                    matched = true;
                    break;
                }
            } else if child.has_tag_name("ELSE") {
                has_else = true;
                if !matched {
                    visit(
                        *child, state, scene, base, cursor, terminated, resources, fallback, load,
                        depth,
                    )?;
                }
                break;
            }
        }
        if !matched && !has_else {
            for child in children.iter().filter(|n| n.has_tag_name("THEN")) {
                visit(
                    *child, state, scene, base, cursor, terminated, resources, fallback, load,
                    depth,
                )?;
            }
        }
        return Ok(());
    }
    if node.has_tag_name("CASE")
        || node.has_tag_name("THEN")
        || node.has_tag_name("ELSE")
        || node.has_tag_name("BLK")
    {
        for child in node.children().filter(|n| n.is_element()) {
            visit(
                child, state, scene, base, cursor, terminated, resources, fallback, load, depth,
            )?;
            if *terminated {
                break;
            }
        }
        return Ok(());
    }
    if node.has_tag_name("SET") {
        let key = node
            .children()
            .find(|n| n.has_tag_name("LF") || n.has_tag_name("GF"))
            .and_then(|n| n.text())
            .context("missing SD2005 flag name")?
            .trim()
            .to_ascii_uppercase();
        let operation = node
            .children()
            .filter(roxmltree::Node::is_element)
            .find(|n| !n.has_tag_name("LF") && !n.has_tag_name("GF"))
            .context("missing SD2005 flag value")?;
        let prefix = format!("${key}:");
        state.flags.retain(|name, _| !name.starts_with(&prefix));
        let value = operation.text().unwrap_or_default().trim();
        match operation.tag_name().name() {
            "STR" => {
                state.flags.remove(&key);
                state.flags.insert(format!("{prefix}{value}"), 1);
            }
            "INT" => {
                state.flags.insert(key, value.parse()?);
            }
            kind @ ("ADD" | "SUB") => {
                let current = state.flags.get(&key).copied().unwrap_or_default();
                let amount = operation
                    .children()
                    .find(|n| n.has_tag_name("INT"))
                    .and_then(|n| n.text())
                    .context("missing SD2005 flag delta")?
                    .parse::<i64>()?;
                let value = if kind == "ADD" {
                    current.saturating_add(amount)
                } else {
                    current.saturating_sub(amount)
                };
                state.flags.insert(key, value);
            }
            kind => bail!("unsupported SD2005 flag value {kind}"),
        }
        return Ok(());
    }
    if node.has_tag_name("GOTO") {
        if arg(0)? == "RESULT" && scene.choice.is_some() {
            return Ok(());
        } else if arg(0)? == "RESULT" {
            scene.next = state.result.clone();
        } else if arg(0)?.starts_with('@') {
            scene.next = route(arg(0)?)?;
        } else if let Some(key) = node
            .children()
            .find(|n| n.has_tag_name("GF"))
            .and_then(|n| n.text())
        {
            scene.next = match key.trim() {
                "DBG_STARTFILE" => "1-A00".into(),
                _ => "1-A00".into(),
            };
        }
        *terminated = !scene.next.is_empty();
        return Ok(());
    }
    if node.has_tag_name("EXIT") || node.has_tag_name("GAMEEND") {
        scene.terminal = true;
        *terminated = true;
        return Ok(());
    }
    if node.has_tag_name("RET") {
        scene.terminal = true;
        *terminated = true;
        return Ok(());
    }
    if node.has_tag_name("CALL") {
        ensure!(depth < 16, "SD2005 subscript call depth exceeded");
        let target = arg(0)?;
        if !target.starts_with('@') && !target.starts_with("UNION@") {
            if target == "DBG_STARTFILE" {
                let bytes = load("1-a00").context("missing SD2005 first scene")?;
                let nested = Scene::parse_with(&bytes, state, load)?;
                scene.next = nested.next;
                scene.terminal = nested.terminal;
                scene.choice = nested.choice;
                scene.actions.extend(nested.actions);
                scene.captions.extend(nested.captions);
                scene.end = scene.end.max(nested.end);
                *cursor = scene.end;
                *terminated = true;
            }
            return Ok(());
        }
        let target = target
            .strip_prefix("UNION@")
            .or_else(|| target.strip_prefix('@'))
            .unwrap_or(target);
        if let Some(bytes) = load(&target.to_ascii_lowercase()) {
            let xml = days_script::decode_text(&bytes)?;
            let doc = roxmltree::Document::parse(xml.trim_start_matches('\u{feff}'))?;
            let root = doc.root_element();
            let mut nested = BTreeMap::new();
            if let Some(resources_node) = root.children().find(|n| n.has_tag_name("RESOURCE")) {
                for resource in resources_node
                    .children()
                    .filter(|n| n.has_tag_name("SCRRES"))
                {
                    if let Some(id) = resource
                        .attribute("no")
                        .and_then(|id| id.parse::<i32>().ok())
                    {
                        nested.insert(
                            id,
                            resource
                                .children()
                                .filter(|n| n.has_tag_name("STR"))
                                .map(|n| n.text().unwrap_or_default().to_owned())
                                .collect(),
                        );
                    }
                }
            }
            let nested_default = nested.keys().next().copied().unwrap_or(-1);
            if let Some(code) = root.children().find(|n| n.has_tag_name("CODE")) {
                for child in code.children().filter(roxmltree::Node::is_element) {
                    visit(
                        child,
                        state,
                        scene,
                        base,
                        cursor,
                        terminated,
                        &nested,
                        nested_default,
                        load,
                        depth + 1,
                    )?;
                    if *terminated {
                        break;
                    }
                }
            }
        }
        return Ok(());
    }
    if !node.has_tag_name("FUNC") {
        return Ok(());
    }
    let name = node.attribute("name").context("missing SD2005 opcode")?;
    let command = match name {
        "SysOff" => Command::SystemMenu(false),
        "SysOn" => Command::SystemMenu(true),
        "ChgBLay" => Command::FilmLayout {
            width: arg(0)?.parse()?,
            height: arg(1)?.parse()?,
            center_x: arg(2)?.parse()?,
            center_y: arg(3)?.parse()?,
        },
        "FilmE_RESET" | "GNScr" | "FilmE_START" | "FilmE_END" | "EAObj" | "CVc" | "TSy"
        | "EndFL" | "EndSV" | "LogoView" | "Title" => return Ok(()),
        "FeelV" => {
            let from = state
                .flags
                .get("LVDIFF")
                .copied()
                .unwrap_or(10)
                .clamp(0, 20);
            let first = state.flags.get("FLAG001").copied().unwrap_or_default();
            let second = state.flags.get("FLAG002").copied().unwrap_or_default();
            let to = second.saturating_sub(first).saturating_add(10).clamp(0, 20);
            state.flags.insert("LVDIFF".to_owned(), to);
            scene.actions.push((*cursor, Command::Feeling { from, to }));
            return Ok(());
        }
        "STOut" => {
            if args.len() == 1 && arg(0)?.starts_with('@') {
                scene.choice.get_or_insert_with(Choice::default).timeout = Some(route(arg(0)?)?);
            } else {
                state.result = arg(0)?.to_owned();
            }
            return Ok(());
        }
        "SSel" => {
            if args.len() == 2 && arg(0)?.starts_with('@') {
                scene
                    .choice
                    .get_or_insert_with(Choice::default)
                    .routes
                    .push((route(arg(0)?)?, arg(1)?.to_owned()));
            } else if args.len() == 2 {
                scene
                    .choice
                    .get_or_insert_with(Choice::default)
                    .routes
                    .push((arg(0)?.to_owned(), arg(1)?.to_owned()));
            }
            return Ok(());
        }
        "SelT" => {
            let choice = scene.choice.get_or_insert_with(Choice::default);
            choice.start = *base + frames(arg(0)?)?;
            choice.end = *base + frames(arg(1)?)?;
            return Ok(());
        }
        "ReFrm" => {
            *base = *cursor;
            return Ok(());
        }
        "Frm" => {
            let next = *base + frames(arg(0)?)?;
            *cursor = next;
            scene.end = scene.end.max(next);
            return Ok(());
        }
        "Txt" | "Txt2" => {
            let id: i32 = arg(1)?.parse()?;
            let start = *base + frames(arg(0)?)?;
            scene.captions.push(Caption {
                start,
                end: if let Some(end) = args.get(2) {
                    *base + frames(end)?
                } else {
                    start + 2 * FPS
                },
                lines: resources
                    .get(&id)
                    .or_else(|| resources.get(&fallback))
                    .cloned()
                    .unwrap_or_default(),
                append: name == "Txt2",
            });
            return Ok(());
        }
        "SET" => unreachable!(),
        "CCg" | "CCgs" | "CCgs1" | "CLMv" | "CMv" | "CMn" => {
            let art = match name {
                "CCgs" | "CCgs1" | "CLCgs" => Art::Cgs,
                "CMv" | "CLMv" => Art::Movie,
                "CMn" => Art::Solid,
                _ => Art::Image,
            };
            Command::Create {
                id: arg(0)?.to_owned(),
                art,
                size: (arg(1)?.parse()?, arg(2)?.parse()?),
                path: if art == Art::Solid {
                    String::new()
                } else {
                    arg(3)?.to_owned()
                },
            }
        }
        "CMMv" => Command::Create {
            id: arg(0)?.to_owned(),
            art: Art::Image,
            size: (arg(1)?.parse()?, arg(2)?.parse()?),
            path: arg(3)?.to_owned(),
        },
        "SZom" => Command::Zoom(arg(0)?.to_owned(), arg(1)?.parse()?, 0),
        "SAZom" => Command::Zoom(arg(0)?.to_owned(), arg(3)?.parse()?, frames(arg(1)?)?),
        "SPos" | "SAPos" => {
            let offset = if name == "SAPos" { 3 } else { 1 };
            let duration = if name == "SAPos" { frames(arg(1)?)? } else { 0 };
            Command::Position(
                arg(0)?.to_owned(),
                arg(offset)?.parse()?,
                arg(offset + 1)?.parse()?,
                duration,
            )
        }
        "SDif" => Command::Colour(arg(0)?.to_owned(), arg(1)?.parse()?, 0),
        "SADif" => Command::Colour(arg(0)?.to_owned(), arg(3)?.parse()?, frames(arg(1)?)?),
        "EObj" | "MErs" | "CLCgs" => Command::Erase(arg(0).unwrap_or("A").to_owned()),
        "LVo" => Command::Voice(arg(1)?.to_owned()),
        "LVc" => Command::LipSync(arg(0)?.to_owned()),
        "LBgm" => Command::Music {
            slot: arg(0)?.parse()?,
            name: arg(1)?.to_owned(),
            gain: 10.0f32
                .powf(arg(2).unwrap_or("-1000").parse::<f32>()? / 2000.0)
                .min(1.0),
        },
        "StBgm" => Command::StopMusic(arg(0)?.parse()?),
        "SBOp" | "SOCmd" | "MObj" | "CSkip" | "StVo" | "LVo2" | "AOff" | "MFd" | "MGCg" => {
            return Ok(());
        }
        _ => bail!("unsupported SD2005 opcode {name}"),
    };
    scene.actions.push((*cursor, command));
    Ok(())
}

fn condition<'a, 'input>(case: roxmltree::Node<'a, 'input>, state: &State) -> Result<bool> {
    let expression = case
        .children()
        .find(roxmltree::Node::is_element)
        .context("empty SD2005 condition")?;
    let operands: Vec<_> = expression
        .children()
        .filter(roxmltree::Node::is_element)
        .map(|n| n.text().unwrap_or_default().trim().to_owned())
        .collect();
    let value = |s: &str| -> i64 {
        s.parse().unwrap_or_else(|_| {
            state
                .flags
                .get(&s.to_ascii_uppercase())
                .copied()
                .unwrap_or_default()
        })
    };
    let text_value = |s: &str| -> String {
        if s.eq_ignore_ascii_case("RESULT") {
            state.result.clone()
        } else if let Some(value) = state.flags.get(&s.to_ascii_uppercase()) {
            value.to_string()
        } else {
            s.to_owned()
        }
    };
    if matches!(expression.tag_name().name(), "LF" | "GF") {
        return Ok(expression
            .text()
            .is_some_and(|name| value(name.trim()) != 0));
    }
    Ok(match expression.tag_name().name() {
        "EQ" => operands.first().zip(operands.get(1)).is_some_and(|(a, b)| {
            if (a.parse::<i64>().is_ok() && b.parse::<i64>().is_ok())
                || state.flags.contains_key(&a.to_ascii_uppercase())
                || state.flags.contains_key(&b.to_ascii_uppercase())
            {
                value(a) == value(b)
            } else {
                text_value(a) == text_value(b)
            }
        }),
        "NE" => operands
            .first()
            .zip(operands.get(1))
            .is_some_and(|(a, b)| value(a) != value(b)),
        "G" => operands
            .first()
            .zip(operands.get(1))
            .is_some_and(|(a, b)| value(a) > value(b)),
        "GE" => operands
            .first()
            .zip(operands.get(1))
            .is_some_and(|(a, b)| value(a) >= value(b)),
        "L" => operands
            .first()
            .zip(operands.get(1))
            .is_some_and(|(a, b)| value(a) < value(b)),
        _ => bail!(
            "unsupported SD2005 condition {}",
            expression.tag_name().name()
        ),
    })
}
