//! The place of a port in the USB tree. When a hub is moved to another socket of the computer, the path to
//! the hub changes but the layout of its ports does not. This is how the same ports are recognized.
use std::collections::HashSet;

/// The path from the root: on Windows parts are separated by `#`, on macOS this is a hexadecimal
/// locationID whose first two digits are the bus and each next one is a port of the next hub.
fn path(port: &str) -> Vec<&str> {
    if port.contains('#') {
        return port.split('#').collect();
    }
    if port.len() != 8 || !port.is_ascii() {
        return vec![port];
    }
    let (bus, rest) = port.split_at(2);
    let rest = rest.trim_end_matches('0');
    std::iter::once(bus).chain((0..rest.len()).map(|i| &rest[i..i + 1])).collect()
}

/// New names for `saved` in the same order if the whole set of ports moved together
/// with the hub. To avoid guessing, all ports must be found, and in exactly one way.
pub fn moved(saved: &[String], now: &HashSet<String>) -> Option<Vec<String>> {
    if saved.len() < 2 || saved.iter().any(|p| now.contains(p)) {
        return None;
    }
    let old: Vec<_> = saved.iter().map(|p| path(p)).collect();
    let shortest = old.iter().map(Vec::len).min()?;
    let common = (0..shortest.saturating_sub(1)).take_while(|&i| old.iter().all(|p| p[i] == old[0][i])).count();
    let new: Vec<_> = now.iter().map(|p| (path(p), p)).collect();
    let mut found = None;
    for (candidate, _) in &new {
        let Some(hub) = candidate.strip_suffix(&old[0][common..]) else { continue };
        let all: Option<Vec<String>> = old
            .iter()
            .map(|p| {
                let want: Vec<_> = hub.iter().chain(&p[common..]).copied().collect();
                new.iter().find(|(path, _)| *path == want).map(|(_, port)| (*port).clone())
            })
            .collect();
        if all.is_some() && found.replace(all).is_some() {
            return None; // several hubs match
        }
    }
    found.flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(saved: &[&str], now: &[&str], want: Option<&[&str]>) {
        let own = |list: &[&str]| list.iter().map(|p| p.to_string()).collect::<Vec<_>>();
        assert_eq!(moved(&own(saved), &own(now).into_iter().collect()), want.map(own), "{saved:?} {now:?}");
    }

    #[test]
    fn follows_a_moved_hub() {
        let saved = ["00234400", "00234200", "00233000", "00231000"];
        // Another socket, another bus, deeper behind one more hub; the order of numbers is kept.
        check(&saved, &["00221000", "00224200", "00223000", "00224400"], Some(&["00224400", "00224200", "00223000", "00221000"]));
        check(&saved, &["01141000", "01144200", "01143000", "01144400", "00500000"], Some(&["01144400", "01144200", "01143000", "01141000"]));
        check(&saved, &["00212100", "00212420", "00212300", "00212440"], Some(&["00212440", "00212420", "00212300", "00212100"]));
        // Nothing changed, a port is missing, or there is too little data.
        check(&saved, &["00234400"], None);
        check(&saved, &["00221000", "00224200", "00223000"], None);
        check(&["00231000"], &["00221000"], None);
        // Two identical hubs: do not guess.
        check(&["00231000", "00232000"], &["00211000", "00212000", "00221000", "00222000"], None);
        check(&["R#U(1)#U(2)", "R#U(1)#U(3)"], &["R#U(4)#U(3)", "R#U(4)#U(2)"], Some(&["R#U(4)#U(2)", "R#U(4)#U(3)"]));
    }
}
