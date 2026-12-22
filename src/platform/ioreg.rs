//! Parsing the macOS device registry. A disk is taken only if it hangs on USB.
use super::{Drive, Scan};
use plist::{Dictionary, Value};
use std::collections::{BTreeMap, HashSet};
use std::io;

/// `system`: the disk the system runs from; a USB disk containing it is not shown.
pub fn parse(xml: &[u8], system: &str) -> io::Result<Scan> {
    if xml.is_empty() {
        return Ok(Scan::default()); // no USB devices at all
    }
    let root = Value::from_reader_xml(xml).map_err(io::Error::other)?;
    let mut scan = Scan::default();
    let mut drives = BTreeMap::new();
    let mut awake = HashSet::new();
    for item in root.as_array().into_iter().flatten().filter_map(Value::as_dictionary) {
        visit(item, None, system, &mut scan, &mut drives, &mut awake);
    }
    // Up to here these are all ports with storage. Keep those without any disk:
    // empty if the storage driver works, and silent if it never got that far.
    scan.empty.retain(|port| !awake.contains(port));
    scan.silent.retain(|port| !awake.contains(port) && !scan.empty.contains(port));
    scan.drives = drives.into_values().collect();
    Ok(scan)
}

fn number(node: &Dictionary, key: &str) -> Option<u64> {
    node.get(key)?.as_unsigned_integer()
}

/// A 32-bit number; the system may return high ports as negative.
fn location(node: &Dictionary) -> Option<u64> {
    let value = node.get("locationID")?;
    let bits = value.as_unsigned_integer().or_else(|| value.as_signed_integer().map(|n| n as u64))?;
    Some(bits & 0xffff_ffff)
}

fn children(node: &Dictionary) -> impl Iterator<Item = &Dictionary> {
    let list = node.get("IORegistryEntryChildren").and_then(Value::as_array);
    list.into_iter().flatten().filter_map(Value::as_dictionary)
}

fn name(node: &Dictionary) -> Option<&str> {
    node.get("BSD Name").and_then(Value::as_string)
}

fn contains(node: &Dictionary, disk: &str) -> bool {
    name(node) == Some(disk) || children(node).any(|child| contains(child, disk))
}

fn visit(
    node: &Dictionary,
    port: Option<u64>,
    system: &str,
    scan: &mut Scan,
    drives: &mut BTreeMap<String, Drive>,
    awake: &mut HashSet<String>,
) {
    let port = location(node).or(port);
    // A hub socket has a locationID too, even an empty one. Only a plugged device has idVendor.
    if let (Some(port), true) = (port, node.contains_key("idVendor")) {
        scan.ports.insert(format!("{port:08x}"));
        // Interface class 8: storage. Keyboards, hubs and phones do not have it.
        if number(node, "bInterfaceClass") == Some(8) {
            scan.silent.insert(format!("{port:08x}"));
        }
    }
    if let (Some(port), Some("IOBlockStorageServices")) = (port, node.get("IOObjectClass").and_then(Value::as_string)) {
        scan.empty.insert(format!("{port:08x}"));
    }
    let whole = node.get("Whole").and_then(Value::as_boolean) == Some(true);
    if let (true, Some(id), Some(port)) = (whole, name(node), port) {
        let size = number(node, "Size").unwrap_or(0);
        if size > 0 {
            awake.insert(format!("{port:08x}")); // the system disk is not "silent" either
        }
        if size > 0 && !contains(node, system) {
            drives.insert(
                id.into(),
                Drive {
                    id: id.into(),
                    port: format!("{port:08x}"),
                    size,
                    sector: number(node, "Preferred Block Size").unwrap_or(512) as u32,
                    writable: node.get("Writable").and_then(Value::as_boolean) != Some(false),
                },
            );
        }
        return; // deeper are only partitions and virtual APFS disks, also marked as Whole
    }
    for child in children(node) {
        visit(child, port, system, scan, drives, awake);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(props: &str, children: &str) -> String {
        format!("<dict>{props}<key>IORegistryEntryChildren</key><array>{children}</array></dict>")
    }

    fn device(location: u64, children: &str) -> String {
        let props = format!("<key>idVendor</key><integer>1</integer><key>locationID</key><integer>{location}</integer>");
        node(&props, children)
    }

    /// A hub socket: it has a locationID but no device.
    fn socket(location: u64, children: &str) -> String {
        node(&format!("<key>locationID</key><integer>{location}</integer>"), children)
    }

    fn media(id: &str, whole: bool, children: &str) -> String {
        let props = format!(
            "<key>BSD Name</key><string>{id}</string><key>Whole</key><{whole}/>\
             <key>Size</key><integer>16000000000</integer><key>Writable</key><true/>\
             <key>Preferred Block Size</key><integer>512</integer>"
        );
        node(&props, children)
    }

    fn scan(items: &str) -> Scan {
        let xml = format!("<?xml version=\"1.0\"?><plist version=\"1.0\"><array>{items}</array></plist>");
        parse(xml.as_bytes(), "disk3").unwrap()
    }

    #[test]
    fn finds_whole_usb_disks_and_their_ports() {
        let stick = device(18, &media("disk4", true, &media("disk4s1", false, "")));
        let hub = device(16, &(socket(18, &stick) + &socket(19, "")));
        // ioreg may show the same device both inside the hub and separately; disk0 is not on USB.
        let scan = scan(&(hub + &stick + &media("disk0", true, "")));
        assert_eq!(scan.drives.len(), 1);
        assert_eq!((scan.drives[0].id.as_str(), scan.drives[0].port.as_str()), ("disk4", "00000012"));
        let mut ports: Vec<_> = scan.ports.iter().map(String::as_str).collect();
        ports.sort();
        assert_eq!(ports, ["00000010", "00000012"], "порожнє гніздо не вважається зайнятим");
        assert!(parse(b"", "disk3").unwrap().drives.is_empty());
    }

    #[test]
    fn ignores_virtual_and_system_disks() {
        let apfs = |disk: &str, container: &str| {
            media(disk, true, &media(&format!("{disk}s2"), false, &media(container, true, "")))
        };
        let scan = scan(&(device(1, &apfs("disk9", "disk10")) + &device(2, &apfs("disk5", "disk3"))));
        let ids: Vec<_> = scan.drives.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["disk9"], "ні контейнер APFS, ні USB-диск із системою");
        assert_eq!(scan.ports.len(), 2);
    }

    fn interface(class: u64, children: &str) -> String {
        let props = format!("<key>idVendor</key><integer>1</integer><key>bInterfaceClass</key><integer>{class}</integer>");
        node(&props, children)
    }

    #[test]
    fn finds_silent_sticks() {
        let empty = media("disk6", true, "").replace("16000000000", "0");
        let scan = scan(
            &[
                device(1, &interface(8, "")),                        // no disk at all
                device(2, &interface(8, &empty)),                    // a disk of zero size
                device(3, &interface(8, &media("disk7", true, ""))), // no partitions, but working
                device(4, &interface(8, &media("disk8", true, &media("disk3", true, "")))), // the system
                device(5, &interface(3, "")),                        // a keyboard
                device(6, &(interface(9, "") + &socket(7, &device(7, &interface(8, ""))))), // a hub with a stick
            ]
            .concat(),
        );
        let mut silent: Vec<_> = scan.silent.iter().map(String::as_str).collect();
        silent.sort();
        assert_eq!(silent, ["00000001", "00000002", "00000007"]);
        let ids: Vec<_> = scan.drives.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["disk7"], "диск без файлової системи теж придатний");
    }

    #[test]
    fn tells_empty_readers_from_silent_sticks() {
        let reader = |media: &str| {
            interface(8, &node("<key>IOObjectClass</key><string>IOBlockStorageServices</string>", media))
        };
        let zero = media("disk6", true, "").replace("16000000000", "0");
        let scan = scan(
            &[
                device(1, &reader("")),                        // a reader without a card
                device(2, &reader(&zero)),                     // the same, but with a disk of zero size
                device(3, &reader(&media("disk7", true, ""))), // a reader with a card
                device(4, &interface(8, "")),                  // a stick that did not wake up
            ]
            .concat(),
        );
        let mut empty: Vec<_> = scan.empty.iter().map(String::as_str).collect();
        empty.sort();
        assert_eq!(empty, ["00000001", "00000002"]);
        assert_eq!(scan.silent.iter().collect::<Vec<_>>(), ["00000004"]);
        assert_eq!(scan.drives.len(), 1);
    }

    #[test]
    fn reads_negative_locations() {
        let scan = scan(&device(1, "").replace("<integer>1</integer><key>IOR", "<integer>-2146435072</integer><key>IOR"));
        assert!(scan.ports.contains("80100000"), "{:?}", scan.ports);
    }
}
