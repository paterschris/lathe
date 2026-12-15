use super::*;

#[test]
fn parse_simulators_filters_non_ios_runtimes() {
    let json = r#"{
        "devices": {
            "com.apple.CoreSimulator.SimRuntime.iOS-26-5": [
                {"name": "iPhone 17 Pro", "udid": "AAA", "state": "Shutdown", "isAvailable": true},
                {"name": "iPhone 17", "udid": "BBB", "state": "Booted", "isAvailable": true}
            ],
            "com.apple.CoreSimulator.SimRuntime.watchOS-11-0": [
                {"name": "Apple Watch", "udid": "CCC", "state": "Shutdown", "isAvailable": true}
            ]
        }
    }"#;
    let devices = parse_simulators(json).unwrap();
    assert_eq!(devices.len(), 2);
    assert!(devices.iter().all(|d| d.kind == AppleDeviceKind::Simulator));
    assert!(
        devices
            .iter()
            .all(|d| d.os_version.as_deref() == Some("iOS 26.5"))
    );
    let booted = devices.iter().find(|d| d.udid.as_ref() == "BBB").unwrap();
    assert_eq!(booted.state, AppleDeviceState::Booted);
}

#[test]
fn parse_simulators_skips_unavailable() {
    let json = r#"{
        "devices": {
            "com.apple.CoreSimulator.SimRuntime.iOS-18-2": [
                {"name": "iPhone 16", "udid": "AAA", "state": "Shutdown", "isAvailable": false}
            ]
        }
    }"#;
    assert!(parse_simulators(json).unwrap().is_empty());
}

#[test]
fn relevant_simulators_keeps_newest_runtime_and_booted() {
    let simulator = |name: &str, os: &str, state: AppleDeviceState| AppleDevice {
        udid: SharedString::from(format!("{name}-{os}")),
        name: SharedString::from(name.to_string()),
        kind: AppleDeviceKind::Simulator,
        state,
        os_version: Some(SharedString::from(os.to_string())),
    };
    let filtered = relevant_simulators(vec![
        simulator("iPhone 16", "iOS 18.2", AppleDeviceState::Shutdown),
        simulator("iPhone 15", "iOS 18.2", AppleDeviceState::Booted),
        simulator("iPhone 17", "iOS 26.5", AppleDeviceState::Shutdown),
    ]);
    assert_eq!(filtered.len(), 2);
    assert_eq!(filtered[0].name.as_ref(), "iPhone 15");
    assert_eq!(filtered[0].state, AppleDeviceState::Booted);
    assert_eq!(filtered[1].name.as_ref(), "iPhone 17");
}

#[test]
fn version_sort_key_orders_major_versions_numerically() {
    assert!(version_sort_key("iOS 26.5") > version_sort_key("iOS 9.3"));
    assert!(version_sort_key("iOS 18.2") > version_sort_key("iOS 18.1"));
}

#[test]
fn parse_physical_devices_maps_connection_state() {
    let json = r#"{
        "result": {
            "devices": [
                {
                    "connectionProperties": {"tunnelState": "connected"},
                    "deviceProperties": {"name": "Chris's iPhone", "osVersionNumber": "26.0"},
                    "hardwareProperties": {"udid": "00008120-000A", "platform": "iOS"}
                },
                {
                    "connectionProperties": {"tunnelState": "disconnected"},
                    "deviceProperties": {"name": "Old iPad", "osVersionNumber": "17.7"},
                    "hardwareProperties": {"udid": "00008101-000B", "platform": "iPadOS"}
                },
                {
                    "connectionProperties": {"tunnelState": "connected"},
                    "deviceProperties": {"name": "Watch"},
                    "hardwareProperties": {"udid": "00008301-000C", "platform": "watchOS"}
                }
            ]
        }
    }"#;
    let devices = parse_physical_devices(json).unwrap();
    assert_eq!(devices.len(), 2);
    assert_eq!(devices[0].state, AppleDeviceState::Connected);
    assert_eq!(devices[0].label().as_ref(), "Chris's iPhone (iOS 26.0)");
    assert!(devices[0].is_usable());
    assert_eq!(devices[1].state, AppleDeviceState::Unavailable);
    assert!(!devices[1].is_usable());
}

#[test]
fn parse_physical_devices_tolerates_empty_result() {
    assert!(
        parse_physical_devices(r#"{"result": {}}"#)
            .unwrap()
            .is_empty()
    );
    assert!(parse_physical_devices(r#"{}"#).unwrap().is_empty());
}

#[test]
fn simulator_label_includes_runtime() {
    let device = AppleDevice {
        udid: SharedString::from("AAA"),
        name: SharedString::from("iPhone 17 Pro"),
        kind: AppleDeviceKind::Simulator,
        state: AppleDeviceState::Shutdown,
        os_version: Some(SharedString::from("iOS 26.5")),
    };
    assert_eq!(device.label().as_ref(), "iPhone 17 Pro (iOS 26.5)");
    assert!(device.is_usable());
}
