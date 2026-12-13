use days_route::{Act, Context, Machine, Next, Routes};
use std::collections::HashMap;
#[derive(Default)]
struct Cx {
    ints: HashMap<String, i32>,
    flags: HashMap<String, bool>,
}
impl Context for Cx {
    fn choice(&self) -> i32 {
        -2
    }
    fn int(&self, n: &str) -> i32 {
        *self.ints.get(n).unwrap_or(&0)
    }
    fn flag(&self, n: &str) -> bool {
        *self.flags.get(n).unwrap_or(&false)
    }
    fn global_flag(&self, _: &str) -> bool {
        false
    }
    fn threshold(&self, _: &str) -> bool {
        false
    }
}
fn main() {
    let dll = std::fs::read(std::env::args().nth(1).expect("route DLL path")).unwrap();
    let m = Machine::recover(&dll).unwrap();
    let r = Routes::recover(&dll).unwrap();
    for mask in 0..8 {
        let mut cx = Cx::default();
        cx.ints.insert("ROUTE".into(), 38);
        cx.ints.insert("SCENE".into(), 3);
        for (i, n) in ["960", "961", "962"].iter().enumerate() {
            cx.flags.insert((*n).into(), mask & (1 << i) != 0);
        }
        let mut resolved = false;
        for pass in 0..10 {
            let route = cx.int("ROUTE") as usize;
            let scene = cx.int("SCENE") as u16;
            let (acts, next) = m.next(route, scene, &cx).expect("recovered transition");
            if pass == 0 {
                assert_eq!(next, Next::Nothing);
                assert!(acts.contains(&Act::SetInt("SCENE".into(), 5)));
            }
            for a in acts {
                match a {
                    Act::SetInt(n, v) => {
                        cx.ints.insert(n, v);
                    }
                    Act::SetFlag(n, v) => {
                        cx.flags.insert(n, v);
                    }
                    _ => {}
                }
            }
            match next {
                Next::Nothing => continue,
                Next::Scene { route, scene } => {
                    println!(
                        "flags {mask}: 38:3 -> 38:5 -> {route}:{scene} {:?}",
                        r.script(route as usize, scene as usize)
                    );
                    assert!(r.script(route as usize, scene as usize).is_some());
                    resolved = true;
                    break;
                }
                other => panic!("unexpected end {other:?}"),
            }
        }
        assert!(resolved, "must continue, not return to title");
    }
    println!(
        "All 8 Shiny Days transition cases passed; caller-supplied DLL, no game data bundled."
    );
}
