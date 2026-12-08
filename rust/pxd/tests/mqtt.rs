//! MQTT end to end against a fake broker: connect with will, subscribe, availability, Home
//! Assistant discovery, outlet states, and a command that switches a (simulated) relay.
use px_relay::topo::Model;
use pxd::config::Config;
use pxd::engine::{Engine, Persist};
use pxd::mqtt::{parse_publish, publish_packet, read_packet};
use pxd::sim::SimBus;
use std::io::Write;
use std::net::TcpListener;
use std::time::{Duration, Instant};

#[test]
fn mqtt_with_home_assistant_discovery() {
    let broker = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = broker.local_addr().unwrap().port();
    let sim = SimBus::desk();
    let mut cfg = Config::for_outlets("8x1", 8);
    cfg.outlets[0].name = "NAS".into();
    cfg.mqtt.enabled = true;
    cfg.mqtt.host = "127.0.0.1".into();
    cfg.mqtt.port = port;
    cfg.mqtt.node_id = "desk".into();
    cfg.mqtt.interval_s = 1;
    cfg.mqtt.allow_switching = true;
    cfg.mqtt.switch_outlets = Some(vec![5]);
    cfg.groups = vec![
        pxd::config::Group {
            id: "lab".into(),
            name: "Lab".into(),
            members: vec![5],
        },
        pxd::config::Group {
            id: "rack".into(),
            name: "Rack".into(),
            members: vec![1, 5],
        },
    ];
    let (engine, shared) =
        Engine::new(Box::new(sim.clone()), Model::Px8x1, cfg, Persist::default());
    std::thread::spawn(move || engine.run());
    std::thread::sleep(Duration::from_millis(1200));
    let s2 = shared.clone();
    std::thread::spawn(move || {
        pxd::mqtt::run(
            s2,
            std::env::temp_dir().join("pxd-test-no-mqtt-password"),
            "test".into(),
        )
    });

    let (mut c, _) = broker.accept().unwrap();
    c.set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let (first, body) = read_packet(&mut c).unwrap().expect("CONNECT");
    assert_eq!(first, 0x10);
    let text = String::from_utf8_lossy(&body);
    assert!(
        text.contains("MQTT")
            && text.contains("pxd-desk")
            && text.contains("pdu/desk/status")
            && text.contains("offline")
    );
    c.write_all(&[0x20, 2, 0, 0]).unwrap();

    let mut msgs: Vec<(String, String, bool)> = Vec::new();
    let mut subscribed = false;
    let collect = |c: &mut std::net::TcpStream,
                   msgs: &mut Vec<(String, String, bool)>,
                   subscribed: &mut bool,
                   secs: u64| {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if let Ok(Some((first, body))) = read_packet(c) {
                match first >> 4 {
                    3 => {
                        let (t, p) = parse_publish(first, &body).unwrap();
                        msgs.push((t, String::from_utf8_lossy(&p).into(), first & 1 == 1));
                    }
                    8 => {
                        if String::from_utf8_lossy(&body).contains("pdu/desk/group/+/set") {
                            *subscribed = true;
                        }
                        c.write_all(&[0x90, 3, body[0], body[1], 0]).unwrap();
                    }
                    _ => {}
                }
            }
        }
    };
    collect(&mut c, &mut msgs, &mut subscribed, 3);
    assert!(subscribed, "subscribed to the command topics");
    let find =
        |msgs: &[(String, String, bool)], t: &str| msgs.iter().rev().find(|m| m.0 == t).cloned();
    assert_eq!(
        find(&msgs, "pdu/desk/status").map(|m| (m.1, m.2)),
        Some(("online".into(), true))
    );
    let sw5 =
        find(&msgs, "homeassistant/switch/desk/outlet5/config").expect("outlet 5 is a switch");
    assert!(sw5.2 && sw5.1.contains(r#""command_topic":"pdu/desk/outlet/5/set""#));
    let sw1 = find(&msgs, "homeassistant/binary_sensor/desk/outlet1/config")
        .expect("outlet 1 read-only over MQTT");
    assert!(sw1.1.contains(r#""name":"NAS""#) && !sw1.1.contains("command_topic"));
    let energy = find(&msgs, "homeassistant/sensor/desk/outlet1_energy/config").unwrap();
    assert!(
        energy.1.contains(r#""device_class":"energy""#)
            && energy.1.contains("total_increasing")
            && energy.1.contains(r#""unit_of_measurement":"Wh""#)
    );
    assert!(find(&msgs, "homeassistant/sensor/desk/inlet_frequency/config").is_some());
    let o1 = find(&msgs, "pdu/desk/outlet/1/state").unwrap();
    let v: serde_json::Value = serde_json::from_str(&o1.1).unwrap();
    assert_eq!(v["state"], "ON");
    assert!(v["current"].as_f64().unwrap() > 0.2 && v["power"].as_f64().unwrap() > 5.0);
    assert!(find(&msgs, "pdu/desk/inlet/state").is_some());
    // Statistics, at connect (nulls where there isn't the history), retained.
    let s = find(&msgs, "pdu/desk/inlet/stats").expect("inlet statistics");
    let v: serde_json::Value = serde_json::from_str(&s.1).unwrap();
    assert!(
        s.2 && v.get("avg_24h").is_some() && v.get("month_cost").is_some(),
        "{v}"
    );
    assert!(find(&msgs, "pdu/desk/outlet/8/stats").is_some());
    assert!(
        find(
            &msgs,
            "homeassistant/sensor/desk/inlet_stats_peak_24h/config"
        )
        .is_some()
    );
    // Groups: "lab" (outlet 5) may be switched, "rack" (1 and 5) may not, as outlet 1 may not.
    assert!(find(&msgs, "homeassistant/switch/desk/group_lab/config").is_some());
    assert!(find(&msgs, "homeassistant/button/desk/group_lab_cycle/config").is_some());
    assert!(find(&msgs, "homeassistant/binary_sensor/desk/group_rack/config").is_some());
    assert!(find(&msgs, "homeassistant/button/desk/outlet5_cycle/config").is_some());
    let rack = find(&msgs, "pdu/desk/group/rack/state").unwrap();
    let v: serde_json::Value = serde_json::from_str(&rack.1).unwrap();
    assert_eq!(
        (v["state"].as_str(), v["on"].as_u64()),
        (Some("ON"), Some(1))
    );

    // Commands: outlet 5 is allowed, outlet 1 isn't.
    c.write_all(&publish_packet("pdu/desk/outlet/5/set", b"ON", false))
        .unwrap();
    c.write_all(&publish_packet("pdu/desk/outlet/1/set", b"OFF", false))
        .unwrap();
    msgs.clear();
    collect(&mut c, &mut msgs, &mut subscribed, 3);
    assert_eq!(sim.control(0x20, 4), 0x11, "outlet 5 switched on via MQTT");
    assert_eq!(sim.control(0x20, 0), 0x11, "outlet 1 untouched");
    let o5 = find(&msgs, "pdu/desk/outlet/5/state").unwrap();
    assert!(o5.1.contains(r#""state":"ON""#));
    let log = shared.log_since(0);
    assert!(
        log.iter()
            .any(|l| l.msg == "outlet 5 on" && l.by.as_deref() == Some("mqtt"))
    );
    assert!(
        log.iter().any(|l| l.kind == "mqtt"
            && l.msg.contains("outlet 1")
            && l.msg.contains("not allowed"))
    );
    assert!(shared.mqtt_status().starts_with("connected"));

    // A retained command (a replay) is ignored; a group command switches its outlets.
    c.write_all(&publish_packet("pdu/desk/outlet/5/set", b"OFF", true))
        .unwrap();
    c.write_all(&publish_packet("pdu/desk/group/rack/set", b"OFF", false))
        .unwrap();
    collect(&mut c, &mut msgs, &mut subscribed, 1);
    assert_eq!(sim.control(0x20, 4), 0x11, "retained OFF ignored");
    assert_eq!(sim.control(0x20, 0), 0x11, "rack not allowed");
    c.write_all(&publish_packet("pdu/desk/group/lab/set", b"OFF", false))
        .unwrap();
    msgs.clear();
    collect(&mut c, &mut msgs, &mut subscribed, 3);
    assert_eq!(sim.control(0x20, 4), 0x20, "lab off: outlet 5");
    let lab = find(&msgs, "pdu/desk/group/lab/state").unwrap();
    assert!(lab.1.contains(r#""state":"OFF""#));
    let log = shared.log_since(0);
    assert!(
        log.iter()
            .any(|l| l.msg.contains("ignored a retained command"))
    );
    assert!(log.iter().any(|l| {
        l.msg
            .contains("switching group rack over MQTT is not allowed")
    }));

    // Rename the node: the old discovery entries, states and availability are deleted (empty retained)
    // on the old connection, then pxd reconnects as the new node.
    shared.config.write().unwrap().mqtt.node_id = "rack-pdu-1".into();
    shared.bump_mqtt();
    msgs.clear();
    collect(&mut c, &mut msgs, &mut subscribed, 2);
    for t in [
        "homeassistant/switch/desk/outlet5/config",
        "homeassistant/binary_sensor/desk/outlet1/config",
        "homeassistant/sensor/desk/outlet1_energy/config",
        "homeassistant/sensor/desk/inlet_frequency/config",
        "pdu/desk/outlet/1/state",
        "pdu/desk/group/lab/state",
        "homeassistant/switch/desk/group_lab/config",
        "pdu/desk/inlet/state",
        "pdu/desk/inlet/stats",
        "pdu/desk/outlet/8/stats",
        "homeassistant/sensor/desk/outlet8_stats_trend/config",
        "pdu/desk/status",
    ] {
        let m = find(&msgs, t).unwrap_or_else(|| panic!("{t} not cleared"));
        assert!(m.1.is_empty() && m.2, "{t}: empty and retained");
    }
    let (mut c2, _) = broker.accept().unwrap();
    c2.set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let (_, body) = read_packet(&mut c2).unwrap().expect("CONNECT");
    assert!(String::from_utf8_lossy(&body).contains("pxd-rack-pdu-1"));
    c2.write_all(&[0x20, 2, 0, 0]).unwrap();
    msgs.clear();
    collect(&mut c2, &mut msgs, &mut subscribed, 3);
    let sw5 = find(&msgs, "homeassistant/switch/rack-pdu-1/outlet5/config").expect("new discovery");
    assert!(sw5.1.contains(r#""unique_id":"rack-pdu-1_outlet5""#));
    assert!(sw5.1.contains(r#""name":"NeoPDU rack-pdu-1""#));
    assert_eq!(
        find(&msgs, "pdu/rack-pdu-1/status").map(|m| m.1),
        Some("online".into())
    );
}
