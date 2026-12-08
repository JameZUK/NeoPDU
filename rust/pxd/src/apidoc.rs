//! The API describing itself: every endpoint with what it does, who may call it, what to send and
//! what comes back. `GET /api/v1/docs` serves this (the web UI's API page renders it and can try
//! each call); `GET /api/v1/openapi.json` is the same as OpenAPI 3.1 for other tools.
//!
//! A test reads the router in `api.rs` and fails if a route isn't described here, or a description
//! has no route: the two can't drift apart.
use serde_json::{Value, json};

/// Who may call an endpoint.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// No sign-in needed.
    Public,
    /// Anyone signed in, or any API token (certificate tokens excepted).
    SignedIn,
    /// A signed-in user (a browser session, not an API token).
    User,
    /// Admins, and operators for the outlets they may switch.
    Switch,
    /// Admins and operators.
    Operate,
    Admin,
    /// Admins, and API tokens with the certificate role.
    AdminOrCertificate,
}

impl Access {
    fn key(self) -> &'static str {
        match self {
            Access::Public => "public",
            Access::SignedIn => "signed_in",
            Access::User => "user",
            Access::Switch => "switch",
            Access::Operate => "operate",
            Access::Admin => "admin",
            Access::AdminOrCertificate => "admin_or_certificate",
        }
    }

    fn words(self) -> &'static str {
        match self {
            Access::Public => "No sign-in needed.",
            Access::SignedIn => "Anyone signed in, and any API token.",
            Access::User => "Signed-in users only (not API tokens): it's about your own sign-in.",
            Access::Switch => {
                "Admins, and operators (users or tokens) for the outlets they may switch."
            }
            Access::Operate => "Admins and operators (users or tokens), not viewers.",
            Access::Admin => "Admins only (users or admin sessions; tokens can't be admins).",
            Access::AdminOrCertificate => {
                "Admins, and API tokens made for installing certificates."
            }
        }
    }
}

pub struct Param {
    pub name: &'static str,
    /// In the path (`{name}`) or the query string.
    pub in_path: bool,
    pub about: &'static str,
    pub example: &'static str,
}

const fn path(name: &'static str, about: &'static str, example: &'static str) -> Param {
    Param {
        name,
        in_path: true,
        about,
        example,
    }
}

const fn query(name: &'static str, about: &'static str, example: &'static str) -> Param {
    Param {
        name,
        in_path: false,
        about,
        example,
    }
}

pub struct Ep {
    pub group: &'static str,
    pub method: &'static str,
    /// Under `/api/v1`, with `{param}`s.
    pub path: &'static str,
    pub summary: &'static str,
    pub about: &'static str,
    pub access: Access,
    pub params: &'static [Param],
    /// An example body (JSON), or "", or a file's description in parentheses (sent as it is).
    pub body: &'static str,
    /// What the body holds, beyond the example.
    pub body_about: &'static str,
    /// What comes back.
    pub returns: &'static str,
    /// An example answer (JSON), or "".
    pub example: &'static str,
    /// What trying it does, said before it's sent ("" for reads).
    pub warn: &'static str,
    /// Why the page doesn't offer to try it, if it doesn't.
    pub no_try: &'static str,
}

const EP: Ep = Ep {
    group: "",
    method: "GET",
    path: "",
    summary: "",
    about: "",
    access: Access::SignedIn,
    params: &[],
    body: "",
    body_about: "",
    returns: "",
    example: "",
    warn: "",
    no_try: "",
};

/// The groups, in order, with what each is for.
pub const GROUPS: &[(&str, &str)] = &[
    (
        "Status",
        "Is it up, what is it, what has happened: the PDU as a whole, its event log, and live updates.",
    ),
    (
        "Outlets",
        "Each outlet's state and meters; switching and cycling; per-outlet settings.",
    ),
    (
        "Beeper",
        "The controller's own alarms sound the beeper: a relay board without supply (the front panel shows \"CbE\"), or the controller's temperature at or beyond a limit (Settings). The alarms standing are in /system's controller part and in /stream.",
    ),
    (
        "Groups",
        "Named sets of outlets, switched together (in power-on order, with the sequence delay). Each has a stable ID for the API and MQTT.",
    ),
    (
        "Sensors",
        "External 1-Wire sensors on the SENSOR port, as stock supports them: temperature (DS18B20, DS18S20 and DS1822 probes), Raritan's DS2438-based sensors (humidity, air pressure, air flow and temperature, as the tag in their memory says), and dry contacts (DS2406). The bus is searched every 3 seconds. A sensor is added to the settings when it's first seen, with stock's default name and thresholds, and kept when unplugged until it's forgotten. Each has a stable ID (\"<device>-<what>\") for the API and MQTT, and a number (stock's sensor ID) for people. Every status change is an event; external sensors don't sound the beeper.",
    ),
    (
        "History",
        "Power and current over time: per minute for the last 24 hours, per 15 minutes for 30 days.",
    ),
    (
        "Settings",
        "How the PDU behaves: power-on states, delays, alarms, Home Assistant (MQTT), and importing the stock firmware's settings.",
    ),
    (
        "Syslog and email",
        "Events sent on as they happen: every event, or the kinds chosen, to a syslog server (RFC 5424 over UDP, TCP or TLS), and by email (batched: the first event waits 30 seconds for others, at most 20 messages an hour). TLS checks the server against the public CAs, or against the one certificate given. A server that's away gets the events when it's back (up to 256 wait).",
    ),
    (
        "Backup and restore",
        "All the settings in one file, to keep or to move to another NeoPDU. With a passphrase it also holds the accounts (users, their sign-in methods, API tokens), the HTTPS certificate and the MQTT and email passwords, encrypted with it. History and the outlets' states aren't in it.",
    ),
    (
        "Firmware",
        "Updates from a NeoPDU update file (.npu): of pxd and the web UI (a program update), or of those and the kernel (a system update). A new version runs on trial, from RAM (a system update's kernel too: the PDU restarts into it): keep it within 10 minutes and it's written to the flash; otherwise, or after a power cut, the version before comes back by itself, as it was. No outlet is switched.",
    ),
    (
        "Network and restart",
        "Address settings are tried at the next restart and kept only once confirmed within 10 minutes; otherwise the PDU goes back to the previous ones by itself.",
    ),
    (
        "HTTPS certificate",
        "The certificate browsers and API clients see. A new one is used for new connections at once.",
    ),
    (
        "SSH",
        "The maintenance shell: on, off or on for a while, and the keys that may log in.",
    ),
    (
        "Users and tokens",
        "Who may sign in, and API tokens for scripts and integrations.",
    ),
    (
        "Signing in",
        "Sessions for browsers. Scripts use an API token instead (header Authorization: Bearer <token>) and need none of these.",
    ),
    (
        "Two-step sign-in",
        "Your own authenticator app, passkeys and recovery codes. Changes need your password again.",
    ),
    (
        "This API",
        "These descriptions, as the API page shows them and as OpenAPI for other tools.",
    ),
];

const SW: &str = "Switches real outlets: whatever is plugged in loses or gets power.";

pub const ENDPOINTS: &[Ep] = &[
    // ---- Status
    Ep {
        group: "Status",
        path: "/health",
        summary: "Is pxd answering?",
        about: "For monitoring (Uptime Kuma, Nagios, a load balancer): 200 while pxd runs.",
        access: Access::Public,
        returns: "Always {\"ok\": true}.",
        example: r#"{"ok": true}"#,
        ..EP
    },
    Ep {
        group: "Status",
        path: "/about",
        summary: "About NeoPDU: this build, its parts and their versions, the hardware",
        about: "The firmware's name, version and the commit it was built from (commit_time: that commit's date; modified: pxd's sources had changes not yet committed); its author (with author_url, their link) and licence; the parts it's made of, each with its version (null when it can't be read) and licence; the hardware; and where pxd runs from (pxd: its path, /flash/pxd/pxd for the flash copy; pxd_written and kernel_image_written: when those files were written). Read from the running system the first time it's asked for; the simulator shows a sample (simulated: true).",
        returns: "About NeoPDU.",
        example: r#"{"name": "NeoPDU", "summary": "Replacement firmware for the Raritan Dominion PX", "version": "0.1.0", "commit": "891c4ae1b2", "commit_time": 1796644837, "modified": false,
 "author": "JameZUK", "author_url": "https://github.com/JameZUK/NeoPDU", "license": "MIT",
 "components": [{"name": "pxd", "version": "0.1.0", "about": "NeoPDU's daemon: ...", "license": "MIT"},
  {"name": "Linux", "version": "6.18.67", "about": "The kernel: build #6 PREEMPT Mon Dec 7 11:16:19 UTC 2026", "license": "GPL-2.0"}],
 "hardware": {"board": "Raritan Dominion PX (KIRA100)", "cpu": "FA526 rev 1 (v4l)", "bogomips": 101.37, "memory_kb": 27260, "flash_kb": 8192},
 "install": {"pxd": "/flash/pxd/pxd", "pxd_written": 1796644791, "kernel_image_written": 1796642728}, "simulated": false}"#,
        ..EP
    },
    Ep {
        group: "Status",
        path: "/system",
        summary: "The PDU: model, firmware, inlet meters, relay boards",
        about: "The model (as stock names it: 8x1, 10x2) and switching_refused: null, or why NeoPDU doesn't switch this unit's outlets (a model it doesn't know, or a relay board that doesn't fit the model). The inlet (the PDU's own supply) with voltage, current, power and energy; the relay boards' health and supply voltage; uptime and clock; what the front panel's display shows now (channel: the 2-digit display, \"L1\" for the line total or \"01\"..\"08\" for an outlet; value: the 3-digit display, a '.' lighting the digit before it); and the controller: its temperature, and the beeper (on: sounding now; the alarms standing, each with a stable id and whether it's silenced; error: why the beeper can't be driven, if it can't).",
        returns: "The PDU's state.",
        example: r#"{"hostname": "pdu", "model": "8x1", "switching_refused": null, "firmware": "0.1.0", "uptime_s": 86400, "time": 1796637162,
 "inlet": {"voltage_v": 235.0, "current_a": 0.58, "power_w": 43.0, "apparent_va": 136.8, "power_factor": 0.31, "frequency_hz": 50.0, "energy_wh": 1520.0},
 "psocs": [{"addr": 32, "ok": true, "voltage_v": 235.0, "errors": 0}], "mqtt": "connected", "network_trial_left_s": null,
 "display": {"channel": "L1", "value": "00.5"},
 "controller": {"temperature_c": 37.5, "beeper": {"on": true, "alarms": [{"id": "supply-0x21", "message": "Relay board 0x21 (outlets 6-8) has no supply", "silenced": false}], "error": null}}}"#,
        ..EP
    },
    Ep {
        group: "Status",
        path: "/events",
        summary: "The event log",
        about: "Switching, sign-ins, setting changes, alarms and errors, newest last. The last 1,000, kept on the flash across restarts.",
        params: &[
            query("since", "Only events after this Unix time (seconds).", "0"),
            query("outlet", "Only this outlet's events.", ""),
        ],
        returns: "Events: time, kind (switch, alarm, auth, config, system, error), outlet if any, message, and who did it.",
        example: r#"[{"t": 1796637162, "kind": "switch", "outlet": 4, "msg": "outlet 4 off", "by": "admin"}]"#,
        ..EP
    },
    Ep {
        group: "Status",
        path: "/stream",
        summary: "Live updates (Server-Sent Events)",
        about: "Stays open. A `state` event (all outlets, the inlet, the controller and the external sensors' readings, like /outlets, /system's inlet and controller, and /sensors; `updated` is when the relay boards were last read, and `now` the PDU's clock as the event was sent, so `now - updated` is the readings' age whatever the PDU's clock says) at most once a second when something changes, `log` events as they happen, and `ended` when the session ends. At most 8 streams at once. In JavaScript: new EventSource('/api/v1/stream').",
        returns: "text/event-stream.",
        example: "",
        ..EP
    },
    // ---- Outlets
    Ep {
        group: "Outlets",
        path: "/outlets",
        summary: "All outlets: state and meters",
        returns: "Each outlet: number, name, on, meters, alarm state, last change and who made it, any switch still to come (`pending`), identify's end (`identify_until`, Unix time) and whether its LED is blinking (`blinking`: identify, or a current alarm, as stock does).",
        example: r#"[{"n": 4, "name": "NAS", "critical": false, "on": true, "current_a": 0.42, "voltage_v": 235.0, "power_w": 61.0, "apparent_va": 98.7, "power_factor": 0.62,
  "energy_wh": 1840.5, "max_current_a": 1.9, "alarm": "none", "last_change": 1796630000, "last_change_by": "admin", "pending": null, "identify_until": null, "blinking": false}]"#,
        ..EP
    },
    Ep {
        group: "Outlets",
        path: "/outlets/{n}",
        summary: "One outlet",
        params: &[path("n", "Outlet number, from 1.", "4")],
        returns: "The outlet, as in /outlets.",
        example: r#"{"n": 4, "name": "NAS", "critical": false, "on": true, "current_a": 0.42, "power_w": 61.0, "alarm": "none", "pending": null, "identify_until": null, "blinking": false}"#,
        ..EP
    },
    Ep {
        group: "Outlets",
        method: "POST",
        path: "/outlets/{n}/actions",
        summary: "Switch an outlet on or off, cycle it, or identify it",
        about: "Cycle: off, then on again after the outlet's cycle delay (or the PDU's). An outlet is switched at most once every 2 seconds; a newer command replaces one still waiting. The answer comes at once; the switch follows (watch /stream or /outlets/{n}). A critical outlet (its settings' critical) is never switched off, only cycled. Identify blinks the outlet's LED, to find it in the rack, and switches nothing: the outlet's identify_until says until when.",
        access: Access::Switch,
        params: &[path("n", "Outlet number, from 1.", "4")],
        body: r#"{"action": "cycle"}"#,
        body_about: "action: \"on\", \"off\", \"cycle\" or \"identify\"; seconds (identify only): how long the LED blinks, 0 to 600 (default 30; 0 stops it).",
        returns: "202 {\"accepted\": true}; 403 if you may not switch it; 409 for \"off\" when it's critical, or when switching is off on this unit (GET /system says why).",
        example: r#"{"accepted": true}"#,
        warn: SW,
        ..EP
    },
    Ep {
        group: "Outlets",
        method: "POST",
        path: "/outlets/actions",
        summary: "Switch several outlets",
        about: "In power-on order, the sequence delay apart (so they don't all start at once).",
        access: Access::Switch,
        body: r#"{"outlets": [4, 5], "action": "on"}"#,
        body_about: "outlets: numbers; action: \"on\", \"off\", \"cycle\" or \"identify\" (with seconds, as for one outlet). You must be allowed to switch every one.",
        returns: "202 {\"accepted\": true}. \"off\" leaves critical outlets on, listed in left_on; 409 if they're all critical.",
        example: r#"{"accepted": true, "left_on": [3]}"#,
        warn: SW,
        ..EP
    },
    Ep {
        group: "Outlets",
        method: "PATCH",
        path: "/outlets/{n}",
        summary: "An outlet's settings",
        about: "Only the fields sent change; null clears one back to the PDU's default.",
        access: Access::Admin,
        params: &[path("n", "Outlet number, from 1.", "4")],
        body: r#"{"name": "NAS", "startup": "last", "cycle_delay_s": 15, "current_warn_a": 4.0, "current_crit_a": 6.0, "critical": false}"#,
        body_about: "name; startup: \"on\", \"off\", \"last\" (as before the power cut) or null (the PDU's default); cycle_delay_s; current_warn_a and current_crit_a: alarm thresholds in amps; critical: never switched off, only cycled, and on at power-up (for the outlet that keeps the PDU on the network). A critical outlet's startup can't be \"off\".",
        returns: "The outlet's settings: name, startup, cycle_delay_s, current_warn_a, current_crit_a, critical.",
        warn: "Changes this outlet's settings.",
        ..EP
    },
    Ep {
        group: "Outlets",
        path: "/outlets/{n}/history",
        summary: "One outlet's power and current over time",
        params: &[
            path("n", "Outlet number, from 1.", "4"),
            query(
                "res",
                "1m (the default: per minute, 24 hours kept), 15m (per 15 minutes, 30 days) or 1h (each hour's average of its 15-minute points).",
                "1m",
            ),
            query(
                "hours",
                "How far back: 1-24 for 1m, 1-720 otherwise (default 24 for 1m, 720 for the others).",
                "1",
            ),
        ],
        returns: "{\"res_s\": seconds per point, \"points\": [[time, W min, W avg, W max, A avg, A max], ...]}",
        example: r#"{"res_s": 60, "points": [[1796633580, 43.96, 44.1, 44.3, 0.62, 0.63]]}"#,
        ..EP
    },
    Ep {
        group: "Outlets",
        path: "/outlets/{n}/stats",
        summary: "One outlet's statistics: averages, comparisons, daily energy and trend",
        about: "As GET /stats gives the inlet, for one outlet, with its daily energy.",
        params: &[
            path("n", "Outlet number, from 1.", "3"),
            query(
                "hours",
                "The range: 1-720 hours back from now (default 24).",
                "24",
            ),
        ],
        returns: "{now, hours, timezone, price, n, range, compare, trend}: as GET /stats's inlet.",
        ..EP
    },
    // ---- Beeper
    Ep {
        group: "Beeper",
        method: "POST",
        path: "/beeper/actions",
        summary: "Silence or test the beeper",
        about: "silence: quiet for the alarms standing now, each until it clears (a new alarm sounds again; the alarms stay listed). test: sounds for half a second, even with the beeper turned off in the settings.",
        access: Access::Operate,
        body: r#"{"action": "silence"}"#,
        body_about: "action: \"silence\" or \"test\".",
        returns: "202 {\"accepted\": true}; the beeper follows within a tenth of a second (watch /stream or /system).",
        example: r#"{"accepted": true}"#,
        warn: "test makes the PDU beep for half a second; silence quiets an alarm until it clears.",
        ..EP
    },
    // ---- Sensors
    Ep {
        group: "Sensors",
        path: "/sensors",
        summary: "All external sensors, their readings and settings, and the bus",
        about: "Every sensor in the settings, by number, connected or not. status: normal, below_lower_critical, below_lower_warning, above_upper_warning, above_upper_critical (measurements; an alarm clears once the value is the hysteresis back inside), alarm (a contact away from its normal state, or one that changed and back between two scans), or unavailable (unplugged, not answering, or no reading yet). bus.unsupported: devices on the bus whose chips neither stock nor NeoPDU reads.",
        returns: "{sensors, bus, altitude_m}. Each sensor: id, number, name, kind (temperature, humidity, air_pressure, air_flow or contact), channel, serial, device, chip, connected, value and unit (°C, %, Pa or m/s; null for contacts and when unavailable), input (contacts: \"open\" or \"closed\"), status, since (when the status last changed), last_seen, location {x, y, z}, thresholds (measurements) and contact {type, normal} (contacts).",
        example: r#"{"sensors": [{"id": "28-0316a2795cff-temperature", "number": 1, "name": "Rack inlet", "kind": "temperature", "channel": 1,
  "serial": "28-0316a2795cff", "device": "28-0316a2795cff", "chip": "DS18B20", "connected": true, "value": 23.38, "unit": "°C", "input": null,
  "status": "normal", "since": 1796630000, "last_seen": 1796640000, "location": {"x": "Rack 3", "y": "front", "z": "40"},
  "thresholds": {"lower_critical": 18.0, "lower_warning": 20.0, "upper_warning": 55.0, "upper_critical": 60.0, "hysteresis": 1.0}},
 {"id": "12-0000001a2b3c-contact1", "number": 2, "name": "Rack 3 door", "kind": "contact", "channel": 1, "serial": "CC24C1223344",
  "device": "12-0000001a2b3c", "chip": "DS2406", "connected": true, "value": null, "unit": "", "input": "closed", "status": "normal",
  "since": 1796630000, "last_seen": 1796640000, "location": {"x": "", "y": "", "z": ""}, "contact": {"type": "contact", "normal": "closed"}}],
 "bus": {"ok": true, "error": null, "devices": 2, "unsupported": []}, "altitude_m": 0.0}"#,
        ..EP
    },
    Ep {
        group: "Sensors",
        path: "/sensors/{id}",
        summary: "One sensor",
        params: &[path(
            "id",
            "The sensor's ID.",
            "28-0316a2795cff-temperature",
        )],
        returns: "The sensor, as in /sensors.",
        example: r#"{"id": "28-0316a2795cff-temperature", "number": 1, "name": "Rack inlet", "kind": "temperature", "value": 23.38, "unit": "°C", "status": "normal"}"#,
        ..EP
    },
    Ep {
        group: "Sensors",
        method: "PATCH",
        path: "/sensors/{id}",
        summary: "A sensor's settings",
        about: "Only the fields sent change; in thresholds, null turns one off. A number another sensor has is swapped with it (stock's \"assign sensor ID\").",
        access: Access::Admin,
        params: &[path(
            "id",
            "The sensor's ID.",
            "28-0316a2795cff-temperature",
        )],
        body: r#"{"name": "Rack inlet", "number": 1, "location": {"x": "Rack 3", "y": "front", "z": "40"},
 "thresholds": {"lower_critical": null, "lower_warning": 15, "upper_warning": 35, "upper_critical": 40, "hysteresis": 1}}"#,
        body_about: "name: 1-32 characters; number: 1-64; location: x, y and z, free text up to 24 characters each; thresholds (measurements): lower_critical <= lower_warning < upper_warning <= upper_critical, in the sensor's unit, and hysteresis: how far back inside an alarm clears; contact (contacts): type (\"contact\", \"smoke\", \"water\" or \"vibration\") and normal (\"open\" or \"closed\": the other state is an alarm).",
        returns: "The sensor, as in /sensors.",
        warn: "Changes this sensor's settings.",
        ..EP
    },
    Ep {
        group: "Sensors",
        method: "DELETE",
        path: "/sensors/{id}",
        summary: "Forget a sensor",
        about: "Only a sensor that isn't connected (409 otherwise). Its settings go; plugged in again, it's a new sensor with stock's defaults.",
        access: Access::Admin,
        params: &[path(
            "id",
            "The sensor's ID.",
            "28-0316a2795cff-temperature",
        )],
        returns: "{}.",
        example: "{}",
        warn: "Forgets this sensor's name, location and thresholds.",
        ..EP
    },
    // ---- Groups
    Ep {
        group: "Groups",
        path: "/groups",
        summary: "All groups, with their members' live state",
        returns: "Each group: id, name, members, state (on, off or mixed), how many are on, whether a switch is still to come, and the members' total power and current.",
        example: r#"[{"id": "rack-a", "name": "Rack A", "members": [4, 5], "state": "mixed", "on": 1, "pending": false, "power_w": 61.0, "current_a": 0.42}]"#,
        ..EP
    },
    Ep {
        group: "Groups",
        path: "/groups/{id}",
        summary: "One group",
        params: &[path(
            "id",
            "The group's ID (lowercase letters, digits, dashes).",
            "rack-a",
        )],
        returns: "The group, as in /groups.",
        ..EP
    },
    Ep {
        group: "Groups",
        method: "POST",
        path: "/groups/{id}/actions",
        summary: "Switch, cycle or identify a group",
        about: "The members in power-on order, the sequence delay apart. You must be allowed to switch every member.",
        access: Access::Switch,
        params: &[path("id", "The group's ID.", "rack-a")],
        body: r#"{"action": "on"}"#,
        body_about: "action: \"on\", \"off\", \"cycle\" or \"identify\" (with seconds, as for one outlet).",
        returns: "202 {\"accepted\": true}. \"off\" leaves critical members on, listed in left_on; 409 if they're all critical.",
        example: r#"{"accepted": true}"#,
        warn: SW,
        ..EP
    },
    Ep {
        group: "Groups",
        method: "PUT",
        path: "/groups",
        summary: "Replace all groups",
        about: "The whole list. A group keeps its ID when renamed; a new one without an ID gets one made from its name. IDs are what MQTT topics and Home Assistant entities use, so changing one changes those.",
        access: Access::Admin,
        body: r#"[{"id": "rack-a", "name": "Rack A", "members": [4, 5]}, {"name": "Lab", "members": [6, 7, 8]}]"#,
        body_about: "id (optional for new groups), name, members (outlet numbers).",
        returns: "The groups, as GET /groups.",
        warn: "Replaces every group: any left out are deleted.",
        ..EP
    },
    // ---- History
    Ep {
        group: "History",
        path: "/history/inlet",
        summary: "The whole PDU's power and current over time",
        params: &[
            query(
                "res",
                "1m (the default: per minute, 24 hours kept), 15m (per 15 minutes, 30 days) or 1h (each hour's average of its 15-minute points).",
                "1m",
            ),
            query(
                "hours",
                "How far back: 1-24 for 1m, 1-720 otherwise (default 24 for 1m, 720 for the others).",
                "1",
            ),
        ],
        returns: "{\"res_s\": seconds per point, \"points\": [[time, W min, W avg, W max, A avg, A max], ...]}",
        example: r#"{"res_s": 60, "points": [[1796633580, 43.96, 44.1, 44.3, 0.62, 0.63]]}"#,
        ..EP
    },
    Ep {
        group: "History",
        path: "/history/outlets",
        summary: "Every outlet's power over time",
        params: &[
            query(
                "res",
                "15m (the default: per 15 minutes, 30 days kept), 1m (per minute, 24 hours) or 1h (each hour's average of its 15-minute points).",
                "15m",
            ),
            query(
                "hours",
                "How far back: 1-24 for 1m, 1-720 otherwise (default 24).",
                "24",
            ),
        ],
        returns: "{\"res_s\": seconds per point, \"outlets\": [[[time, W avg], ...] for outlet 1, ...]}",
        example: r#"{"res_s": 900, "outlets": [[[1796630400, 14.8], [1796631300, 15.1]], [[1796630400, 0.0], [1796631300, 0.0]]]}"#,
        ..EP
    },
    Ep {
        group: "History",
        path: "/history/daily",
        summary: "Each day's energy, for a year",
        about: "Days are local days in the timezone setting (a daylight saving change makes one of 23 or 25 hours). The last 30 come from the 15-minute history, so a timezone change shows there at once; days before are the totals kept when each day ended (a year of them), with the boundaries of the timezone they ended in. Days without history are left out; today so far is last.",
        params: &[query(
            "days",
            "How many days back, today included: 1-366 (default 366).",
            "366",
        )],
        returns: "{\"timezone\": the setting, \"res\": \"day\", \"inlet\": [[local midnight, Wh, average W, coverage, peak W], ...], \"outlets\": [[...] for outlet 1, ...]}, oldest first. Average W: the energy over the time with history; coverage: the share of the day's 15-minute buckets with history (today's: of those so far).",
        example: r#"{"timezone": "Europe/London", "res": "day", "inlet": [[1765152000, 1032.4, 43.0, 1.0, 74.0], [1796688000, 527.0, 43.9, 1.0, 73.4]], "outlets": [[[1765152000, 350.1, 14.6, 1.0, 17.0], [1796688000, 178.8, 14.9, 1.0, 17.2]]]}"#,
        ..EP
    },
    Ep {
        group: "History",
        path: "/stats",
        summary: "Statistics: averages, comparisons, daily energy, trend and cost",
        about: "For the inlet (the whole PDU) and each outlet. range: the last `hours`: average, lowest (the load that's always there) and highest power, energy, cost, and coverage (the share of the range with history; a PDU that was off or is new has less). compare: the last 24 hours against the 24 before, the last 7 days against the 7 before; change is a fraction (0.12 = 12 % more), null without half of each window or under 0.5 W before. trend: the inlet's energy per local day for the last 30 days (the timezone setting's days, so a daylight saving change makes a day of 23 or 25 hours; today so far last), the slope of the daily average over complete days (W a day, from 7 days of history), a 30-day month at the last 7 days' average, with its cost, and the energy of the last 365 days (today's included; the days with history are year_days, see GET /history/daily). Costs need a price per kWh (PATCH /settings).",
        params: &[query(
            "hours",
            "The range: 1-720 hours back from now (default 24; up to 24 from the 1-minute history, longer from the 15-minute).",
            "24",
        )],
        returns: "{now, hours, timezone, price: {per_kwh, currency} or null, inlet: {range, compare, trend}, outlets: [{n, range (with share: of the inlet's energy), compare, trend (without days)}, ...]}. range: {avg_w, min_w, peak_w, energy_wh, cost, coverage}; compare: {day, week}, each {now_w, before_w, change}; trend: {days: [[local midnight, Wh, average W, coverage], ...], w_per_day, month_kwh, month_cost, year_kwh, year_cost, year_days}.",
        example: r#"{"now": 1796731200, "hours": 24, "timezone": "Europe/London", "price": {"per_kwh": 0.25, "currency": "GBP"},
 "inlet": {"range": {"avg_w": 43.9, "min_w": 13.1, "peak_w": 73.4, "energy_wh": 1053.6, "cost": 0.26, "coverage": 1.0},
  "compare": {"day": {"now_w": 43.9, "before_w": 41.2, "change": 0.066}, "week": {"now_w": 42.0, "before_w": 42.3, "change": -0.007}},
  "trend": {"days": [[1794268800, 1010.2, 42.1, 1.0], [1796688000, 527.0, 43.9, 1.0]], "w_per_day": 0.12, "month_kwh": 30.24, "month_cost": 7.56, "year_kwh": 371.9, "year_cost": 92.98, "year_days": 365}},
 "outlets": [{"n": 1, "range": {"avg_w": 14.9, "min_w": 13.0, "peak_w": 17.2, "energy_wh": 357.6, "cost": 0.09, "coverage": 1.0, "share": 0.339},
  "compare": {"day": {"now_w": 14.9, "before_w": 14.6, "change": 0.021}, "week": {"now_w": 14.7, "before_w": 14.7, "change": 0.0}},
  "trend": {"w_per_day": 0.01, "month_kwh": 10.58, "month_cost": 2.65, "year_kwh": 128.4, "year_cost": 32.1, "year_days": 365}}]}"#,
        ..EP
    },
    // ---- Settings
    Ep {
        group: "Settings",
        path: "/settings",
        summary: "The PDU's settings",
        about: "Outlet names and power-on states, delays, alarm thresholds, groups, the beeper and the controller's temperature limits, the external sensors' settings, the site's altitude, the price of energy and the timezone. The MQTT part is for admins only.",
        returns: "The settings.",
        example: r#"{"startup_default": "last", "sequence_delay_ms": 1000, "cycle_delay_s": 10, "current_hysteresis_a": 0.1,
 "outlets": [{"name": "NAS", "startup": null, "cycle_delay_s": null, "current_warn_a": null, "current_crit_a": null}], "groups": [],
 "controller": {"beeper": true, "temperature_low_c": 20.0, "temperature_high_c": 65.0}, "sensors": [], "sensor_imports": [], "altitude_m": 0.0,
 "price_per_kwh": 0.25, "currency": "GBP", "timezone": "Europe/London"}"#,
        ..EP
    },
    Ep {
        group: "Settings",
        method: "PATCH",
        path: "/settings",
        summary: "Change the PDU's settings",
        about: "Only the fields sent change.",
        access: Access::Admin,
        body: r#"{"startup_default": "last", "sequence_delay_ms": 1000, "cycle_delay_s": 10, "current_hysteresis_a": 0.1,
 "controller": {"beeper": true, "temperature_low_c": 20, "temperature_high_c": 65}, "altitude_m": 0,
 "price_per_kwh": 0.25, "currency": "GBP", "timezone": "Europe/London"}"#,
        body_about: "startup_default: \"on\", \"off\" or \"last\", for outlets without their own; sequence_delay_ms: between outlets switched together; cycle_delay_s: off time in a cycle; current_hysteresis_a: how far below a threshold an alarm clears. controller (each field optional): beeper: whether alarms sound it; temperature_low_c / temperature_high_c: the controller's temperature limits (-40 to 125 °C, at least 2 °C apart; an alarm at or beyond one, cleared 1 °C back inside). altitude_m: the site's height above sea level, 0-10000 m, which air pressure sensors correct for. price_per_kwh: what a kWh costs, more than 0 and at most 100, or null for no costs; currency: its ISO 4217 code (GBP, EUR, USD), or \"\" to show costs as plain numbers. timezone: an IANA name from GET /settings/timezones (default UTC): the PDU's days, for the statistics' daily energy.",
        returns: "The settings.",
        warn: "Changes the PDU's settings.",
        ..EP
    },
    Ep {
        group: "Settings",
        path: "/settings/timezones",
        summary: "The timezones the PDU knows",
        about: "IANA names, for the timezone setting (PATCH /settings). Each is evaluated from its current rule, daylight saving time included.",
        returns: "{\"timezones\": [names, in order]}",
        example: r#"{"timezones": ["Africa/Abidjan", "Africa/Accra", "...", "Europe/London", "...", "UTC"]}"#,
        ..EP
    },
    Ep {
        group: "Settings",
        path: "/settings/mqtt",
        summary: "Home Assistant (MQTT) settings and connection",
        access: Access::Admin,
        returns: "The settings (the password only as password_set), and status: disabled, connecting, connected, or the last error.",
        example: r#"{"enabled": true, "host": "mqtt.lan", "port": 8883, "tls": true, "ca": "", "username": "pdu", "password_set": true, "node_id": "pdu", "base_topic": "pdu",
 "discovery_prefix": "homeassistant", "interval_s": 10, "allow_switching": true, "switch_outlets": [4, 5, 6], "status": "connected"}"#,
        ..EP
    },
    Ep {
        group: "Settings",
        method: "PATCH",
        path: "/settings/mqtt",
        summary: "Change the Home Assistant (MQTT) settings",
        about: "Only the fields sent change. The connection restarts with the new settings; entities for outlets and groups appear in Home Assistant by MQTT discovery.",
        access: Access::Admin,
        body: r#"{"enabled": true, "host": "mqtt.lan", "port": 8883, "tls": true, "username": "pdu", "password": "…", "allow_switching": true, "switch_outlets": [4, 5, 6]}"#,
        body_about: "tls: MQTT over TLS (usually port 8883), the broker's certificate checked against ca (PEM: that certificate or its CA) or, ca blank, the public CAs. password: a string sets it, null clears it, left out keeps it. switch_outlets: which outlets MQTT may switch (null: all), when allow_switching.",
        returns: "The settings, as GET /settings/mqtt.",
        warn: "Changes and reconnects the MQTT connection.",
        ..EP
    },
    Ep {
        group: "Settings",
        method: "POST",
        path: "/import/stock",
        summary: "Import the stock Raritan firmware's settings",
        about: "Outlet names, power-on states, delays and thresholds, the external sensors' settings (kept until each sensor is connected, then applied) and the site's altitude, from a stock configuration (its !config and !system texts) or from this unit's own stock flash. Send apply: false first for a preview of what would change.",
        access: Access::Admin,
        body: r#"{"from_flash": true, "apply": false}"#,
        body_about: "config and system: the stock files' text, or from_flash: true; apply: false previews, true applies.",
        returns: "What was (or would be) imported, and what was left out.",
        ..EP
    },
    // ---- Syslog and email
    Ep {
        group: "Syslog and email",
        path: "/settings/syslog",
        summary: "Syslog settings and status",
        access: Access::Admin,
        returns: "The settings (port 0 = the transport's own: 514, or 6514 for TLS; facility 16 = local0; kinds empty = all), and status: state (disabled, waiting, ok, error), error, last_sent, queued, dropped.",
        example: r#"{"enabled": true, "host": "syslog.lan", "port": 0, "transport": "udp", "ca": "", "facility": 16, "kinds": [],
 "status": {"state": "ok", "error": null, "last_sent": 1796651072, "queued": 0, "dropped": 0}}"#,
        ..EP
    },
    Ep {
        group: "Syslog and email",
        method: "PATCH",
        path: "/settings/syslog",
        summary: "Change the syslog settings",
        access: Access::Admin,
        body: r#"{"enabled": true, "host": "syslog.lan", "transport": "tcp", "kinds": ["alarm", "error", "switch"]}"#,
        body_about: "Any of the settings. transport: udp, tcp or tls; ca: a PEM certificate or CA to trust only (TLS), empty for the public CAs; kinds: alarm, auth, bus, config, cycle, error, mqtt, psoc, sensor, switch, system.",
        returns: "The settings and status, as GET.",
        warn: "Changes where the PDU's events go.",
        ..EP
    },
    Ep {
        group: "Syslog and email",
        method: "POST",
        path: "/settings/syslog/test",
        summary: "Send a syslog test message",
        about: "With the saved settings, changed by any in the body (which aren't saved): a form can be tried before it's kept.",
        access: Access::Admin,
        body: r#"{"host": "syslog.lan", "transport": "udp"}"#,
        body_about: "Optional: settings to try instead of the saved ones.",
        returns: "sent: true, or 502 with what went wrong. Over UDP nothing comes back: check the server.",
        warn: "Sends a test message to the syslog server.",
        ..EP
    },
    Ep {
        group: "Syslog and email",
        path: "/settings/email",
        summary: "Email settings and status",
        access: Access::Admin,
        returns: "The settings (port 0 = the security's own: 587 STARTTLS, 465 TLS, 25 none; kinds empty = all), password_set (the password is never shown), and status, as for syslog.",
        example: r#"{"enabled": true, "server": "smtp.example.org", "port": 0, "security": "starttls", "ca": "", "username": "pdu@example.org", "from": "pdu@example.org", "to": ["me@example.org"],
 "kinds": ["alarm", "error", "sensor", "system"], "password_set": true, "status": {"state": "ok", "error": null, "last_sent": 1796651072, "queued": 0, "dropped": 0}}"#,
        ..EP
    },
    Ep {
        group: "Syslog and email",
        method: "PATCH",
        path: "/settings/email",
        summary: "Change the email settings",
        access: Access::Admin,
        body: r#"{"enabled": true, "server": "smtp.example.org", "security": "starttls", "username": "pdu@example.org", "password": "app password", "from": "pdu@example.org", "to": ["me@example.org"]}"#,
        body_about: "Any of the settings. security: starttls, tls or none (none only without a user name: a password only goes over TLS); password: a string sets it, null clears it, absent keeps it.",
        returns: "The settings and status, as GET.",
        warn: "Changes who gets the PDU's events by email.",
        ..EP
    },
    Ep {
        group: "Syslog and email",
        method: "POST",
        path: "/settings/email/test",
        summary: "Send a test email",
        about: "With the saved settings, changed by any in the body (which aren't saved, a password included).",
        access: Access::Admin,
        body: r#"{}"#,
        body_about: "Optional: settings (and a password) to try instead of the saved ones.",
        returns: "sent: true, or 502 with what the server said.",
        warn: "Sends a test email to the addresses set.",
        ..EP
    },
    // ---- Backup and restore
    Ep {
        group: "Backup and restore",
        method: "POST",
        path: "/backup",
        summary: "Download a backup",
        about: "One JSON file (Content-Disposition names it neopdu-<hostname>-<date>.json): the settings (outlets, groups, sensors, MQTT, the controller), the network settings and SSH (its setting and public keys), readable. With a passphrase (at least 8 characters) the accounts, the HTTPS certificate with its key and the MQTT and email passwords are in it too, encrypted (Argon2id and ChaCha20-Poly1305): keep the passphrase, nothing can open them without it. Making the key takes a few seconds on the PDU.",
        access: Access::Admin,
        body: r#"{"passphrase": "a long phrase you'll remember"}"#,
        body_about: "passphrase: optional; without it the file has the settings only. An empty body is the same as no passphrase.",
        returns: "The backup: format, version, created, hostname, firmware, outlets, settings, network, ssh, and secrets (sealed) with a passphrase.",
        warn: "Makes a backup (an event says so). Nothing on the PDU changes.",
        ..EP
    },
    Ep {
        group: "Backup and restore",
        method: "POST",
        path: "/backup/restore",
        summary: "Restore from a backup",
        about: "Send apply: false first: the answer says what the file holds and what would change. Parts: settings, network, ssh, and with the passphrase accounts, certificate and passwords (MQTT's and the email server's); by default everything the file has except the network settings. Settings, SSH, the certificate and the passwords take effect at once. Network settings are tried after the next restart and kept only if confirmed within 10 minutes. Restoring accounts signs everyone out, this session too. The file must come from a PDU with as many outlets as this one.",
        access: Access::Admin,
        body: r#"{"backup": {"format": "neopdu-backup", "version": 1, "...": "..."}, "passphrase": "a long phrase you'll remember", "parts": ["settings", "ssh", "accounts"], "apply": false}"#,
        body_about: "backup: the file's JSON as it is; passphrase: for its sealed part; parts: what to restore (optional); apply: false previews, true restores.",
        returns: "backup (where and when it was made, whether it's sealed), available and parts, changes (one line each), warnings, applied, and signed_out (accounts were restored: sign in again with the backup's).",
        example: r#"{"backup": {"created": 1796651072, "hostname": "rack-pdu-1", "firmware": "0.1.0", "sealed": true}, "available": ["settings", "network", "ssh", "accounts", "certificate", "passwords"],
 "parts": ["settings", "ssh", "accounts", "certificate", "passwords"], "changes": ["outlet 2.name: \"Monitors\" -> \"Screens\""], "warnings": [], "applied": false, "signed_out": false}"#,
        no_try: "It needs a backup file: use Settings, Backup.",
        ..EP
    },
    // ---- Firmware
    Ep {
        group: "Firmware",
        path: "/firmware",
        summary: "Versions and updates",
        access: Access::Admin,
        returns: "running (version, commit, built, modified: a test build) and running_from (trial, update: kept in the flash, system_image); system_image (the version built in); kernel (the running kernel's release), kernel_build (its build stamp) and system_kernel (the build stamp of the kernel on the flash, the one that starts); update (the one in the flash: build, at, by, signed, disabled); trial (build, kernel: a system update's kernel, system: true for a system update, by, at, signed, left_s); undone (a version that wasn't kept, and why); staged (uploaded, not installed; kernel: a system update's); phase (idle, restarting, keeping, failed) and error; possible (false: pxd doesn't run from NeoPDU's own flash); trusted_keys (fingerprints); free_kib (on the flash).",
        example: r#"{"running": {"version": "0.1.0", "commit": "c787bad6e9", "built": 1796651072, "modified": false}, "running_from": "system_image",
 "system_image": {"version": "0.1.0", "commit": "c787bad6e9", "built": 1796651072, "modified": false}, "kernel": "6.18.67 #8", "kernel_build": "20261208T0657Z c787bad", "system_kernel": "20261208T0657Z c787bad",
 "update": null, "trial": null, "undone": null,
 "staged": null, "phase": "idle", "error": null, "possible": true, "trusted_keys": [], "free_kib": 3292}"#,
        ..EP
    },
    Ep {
        group: "Firmware",
        method: "POST",
        path: "/firmware/upload",
        summary: "Upload an update",
        about: "The .npu file as the body, up to 7 MB: curl --data-binary @neopdu.npu -H \"Authorization: Bearer $TOKEN\" https://<pdu>/api/v1/firmware/upload. Checked (every file's SHA-256, the signature if it has one, that its pxd is for this CPU and the kernel's ABI; a system update's kernel image as U-Boot checks it, and that it's for this PDU; that keeping it would fit on the flash, and a system update in RAM) and unpacked into RAM. Nothing is installed yet. Make one on dev with tools/make-update.sh.",
        access: Access::Admin,
        body: "(the update file)",
        body_about: "The .npu file's bytes (Content-Type application/octet-stream).",
        returns: "As GET /firmware, with staged and warnings (not signed, older than the version running, the version running, a test build); 400 with the reason if refused.",
        warn: "Puts an update in RAM, ready to install. Nothing changes until it's installed.",
        no_try: "It needs an update file: use Settings, Firmware.",
        ..EP
    },
    Ep {
        group: "Firmware",
        method: "DELETE",
        path: "/firmware/staged",
        summary: "Drop the uploaded update",
        access: Access::Admin,
        returns: "As GET /firmware.",
        warn: "Drops the uploaded update.",
        ..EP
    },
    Ep {
        group: "Firmware",
        method: "POST",
        path: "/firmware/install",
        summary: "Run the uploaded update, on trial",
        about: "pxd restarts into the uploaded version (from RAM) on trial for 10 minutes; a system update's kernel starts too (kexec: the PDU restarts without a reset, and its kernel, pxd and web UI run from RAM). POST /firmware/keep keeps it; otherwise, or after a power cut, the version before comes back as it was (a system update's by a reset). One that stops within a minute three times is undone too. The web UI and API are away for about 15 seconds, about a minute for a system update; no outlet is switched. An update not signed by a trusted key needs allow_unsigned: true.",
        access: Access::Admin,
        body: r#"{"allow_unsigned": false}"#,
        body_about: "allow_unsigned: install an update that isn't signed by a key this NeoPDU trusts (optional; an empty body is false).",
        returns: "202 and the status, then pxd restarts (or the PDU, into a system update's kernel); 409 with the reason if not (nothing uploaded, a version already on trial, not signed, the kernel couldn't be loaded).",
        warn: "Restarts pxd into the uploaded version (outlets stay as they are).",
        ..EP
    },
    Ep {
        group: "Firmware",
        method: "POST",
        path: "/firmware/keep",
        summary: "Keep the version on trial",
        about: "Written to the flash in the background, in place of the update there before (about half a minute: phase is keeping, then idle, or failed with error). A system update's program becomes the system image's, then its kernel is written and read back before it replaces /uImage (under a minute); a power cut part way leaves the kernel before, which starts the new program. From then on it's the version that starts. Writing it doesn't restart anything.",
        access: Access::Admin,
        returns: "202 and the status.",
        warn: "Writes the version on trial to the flash.",
        ..EP
    },
    Ep {
        group: "Firmware",
        method: "POST",
        path: "/firmware/revert",
        summary: "Undo the version on trial, or remove the kept update",
        about: "On trial: back to the version before, now (a system update's by a reset). Running a kept update: it's removed from the flash and pxd restarts into the system image's version. Running the system image's version with an update in the flash (a disabled one): that's removed. No outlet is switched.",
        access: Access::Admin,
        returns: "202, the status and restarting (true: pxd restarts now).",
        warn: "Goes back to an earlier version: pxd may restart (outlets stay as they are).",
        ..EP
    },
    // ---- Network and restart
    Ep {
        group: "Network and restart",
        path: "/settings/network",
        summary: "Network settings and status",
        access: Access::Admin,
        returns: "saved (in use), next (saved for the next restart), trying (on trial now), rejected (a trial that wasn't kept), and status: the live address, link, DHCP lease and NTP.",
        example: r#"{"saved": {"hostname": "pdu", "dhcp": true, "address": "169.254.100.100/16", "gateway": "", "dns": [], "ntp": []}, "next": null, "trying": null, "rejected": null,
 "trial_left_s": null, "status": {"address": "192.0.2.23/24", "gateway": "192.0.2.1", "source": "dhcp", "link": {"up": true, "speed_mbps": 100}}}"#,
        ..EP
    },
    Ep {
        group: "Network and restart",
        method: "PUT",
        path: "/settings/network",
        summary: "New network settings, tried at the next restart",
        about: "Saved as `next`. At the next restart they're tried for 10 minutes; POST /settings/network/confirm keeps them, otherwise the PDU restarts with the old ones.",
        access: Access::Admin,
        body: r#"{"hostname": "pdu", "dhcp": true, "address": "192.0.2.23/24", "gateway": "192.0.2.1", "dns": ["192.0.2.1"], "ntp": []}"#,
        body_about: "dhcp: true uses DHCP (address etc. only until a lease comes); false uses address (a.b.c.d/prefix), gateway and dns.",
        returns: "The network settings, as GET.",
        warn: "Saves new network settings for the next restart (nothing changes until then).",
        ..EP
    },
    Ep {
        group: "Network and restart",
        method: "DELETE",
        path: "/settings/network/next",
        summary: "Forget network settings waiting for the next restart",
        access: Access::Admin,
        returns: "The network settings.",
        warn: "Discards the saved, untried network settings.",
        ..EP
    },
    Ep {
        group: "Network and restart",
        method: "DELETE",
        path: "/settings/network/rejected",
        summary: "Dismiss the note about a trial that wasn't kept",
        access: Access::Admin,
        returns: "The network settings.",
        ..EP
    },
    Ep {
        group: "Network and restart",
        method: "POST",
        path: "/settings/network/confirm",
        summary: "Keep the network settings on trial",
        access: Access::Admin,
        returns: "The network settings; 409 if none are on trial.",
        warn: "Keeps the network settings on trial for good.",
        ..EP
    },
    Ep {
        group: "Network and restart",
        method: "POST",
        path: "/settings/network/undo",
        summary: "Give up the network settings on trial now",
        about: "Restarts with the previous settings at once, instead of waiting for the trial to run out.",
        access: Access::Admin,
        returns: "202; the PDU then restarts (about 40 s).",
        no_try: "It restarts the PDU: use Settings, Network.",
        ..EP
    },
    Ep {
        group: "Network and restart",
        method: "POST",
        path: "/system/reboot",
        summary: "Restart the PDU",
        about: "pxd saves its state and the PDU restarts (about 40 s). The outlets stay as they are.",
        access: Access::Admin,
        returns: "202; then nothing answers until it's back.",
        no_try: "It restarts the PDU: use System, Restart.",
        ..EP
    },
    // ---- HTTPS certificate
    Ep {
        group: "HTTPS certificate",
        path: "/settings/tls",
        summary: "The certificate in use, and the previous one",
        access: Access::SignedIn,
        returns: "current and previous: subject, issuer, names, validity, key type, SHA-256 fingerprint; hostname; notes (expiring, self-signed, not for this name).",
        example: r#"{"current": {"subject": "CN=pdu.example.com", "issuer": "CN=R11,O=Let's Encrypt,C=US", "names": ["pdu.example.com"], "not_before": 1790000000,
 "not_after": 1797776000, "key": "ECDSA P-256", "sha256": "A5:61:…", "self_signed": false, "chain": 2}, "previous": null, "hostname": "pdu", "served": true, "notes": []}"#,
        ..EP
    },
    Ep {
        group: "HTTPS certificate",
        method: "PUT",
        path: "/settings/tls",
        summary: "Install a certificate",
        about: "Checked first: the key must match the certificate, it must not have expired, and the key must be ECDSA P-256/P-384 or RSA 2048-4096. The pair in use becomes the previous one. For an ACME client's deploy hook, send the key and chain as one PEM body: cat privkey.pem fullchain.pem | curl -X PUT --data-binary @- -H \"Authorization: Bearer $TOKEN\" https://<pdu>/api/v1/settings/tls",
        access: Access::AdminOrCertificate,
        body: r#"{"certificate": "-----BEGIN CERTIFICATE-----\n…", "key": "-----BEGIN PRIVATE KEY-----\n…"}"#,
        body_about: "JSON as shown, or (with any other Content-Type) the key and chain as one PEM text.",
        returns: "The new certificate's details and any warnings; 400 with the reason if refused (the current one stays).",
        no_try: "It needs a real key and certificate: use Settings, HTTPS certificate.",
        ..EP
    },
    Ep {
        group: "HTTPS certificate",
        method: "POST",
        path: "/settings/tls/previous",
        summary: "Go back to the previous certificate",
        access: Access::Admin,
        returns: "As GET /settings/tls; 409 if there's no previous one.",
        warn: "Swaps the certificate: browsers may warn until it's accepted again.",
        ..EP
    },
    Ep {
        group: "HTTPS certificate",
        method: "POST",
        path: "/settings/tls/self-signed",
        summary: "Make a new self-signed certificate",
        access: Access::Admin,
        returns: "As GET /settings/tls.",
        warn: "Replaces the certificate with a new self-signed one: browsers will warn, and passkeys stop working until a trusted one is installed.",
        ..EP
    },
    // ---- SSH
    Ep {
        group: "SSH",
        path: "/settings/ssh",
        summary: "SSH server state and keys",
        access: Access::Admin,
        returns: "enabled (the setting), on (now), running, until_left_s (on for a while), rescue (on because pxd kept failing), open sessions, port, keys.",
        example: r#"{"enabled": false, "on": true, "running": true, "until_left_s": 3540, "rescue": false, "sessions": 1, "port": 22, "max_minutes": 1440,
 "keys": [{"id": "51d76c365786b802", "kind": "Ed25519", "comment": "admin@laptop", "fingerprint": "SHA256:Udds…"}], "keys_saved": true}"#,
        ..EP
    },
    Ep {
        group: "SSH",
        method: "PUT",
        path: "/settings/ssh",
        summary: "Turn SSH on or off, or on for a while",
        access: Access::Admin,
        body: r#"{"enabled": true, "minutes": 60}"#,
        body_about: "enabled; minutes (with enabled: true): on for that long, then off again, the setting left off.",
        returns: "As GET /settings/ssh.",
        warn: "Turns the SSH server on or off (off ends open sessions).",
        ..EP
    },
    Ep {
        group: "SSH",
        method: "POST",
        path: "/settings/ssh/keys",
        summary: "Allow a key to log in",
        access: Access::Admin,
        body: r#"{"key": "ssh-ed25519 AAAAC3Nza… admin@laptop"}"#,
        body_about: "key: one line of a .pub file (Ed25519, ECDSA, or RSA of 2048 bits or more).",
        returns: "201, as GET /settings/ssh.",
        warn: "Lets whoever holds this key's private half log in as root.",
        ..EP
    },
    Ep {
        group: "SSH",
        method: "DELETE",
        path: "/settings/ssh/keys/{id}",
        summary: "Remove a key",
        access: Access::Admin,
        params: &[path(
            "id",
            "The key's id, from GET /settings/ssh.",
            "51d76c365786b802",
        )],
        returns: "As GET /settings/ssh.",
        warn: "Removes the key: whoever holds it can no longer log in.",
        ..EP
    },
    // ---- Serial console
    Ep {
        group: "SSH",
        path: "/settings/console",
        summary: "The serial console's setting",
        access: Access::Admin,
        returns: "mode (off, password or open; off until set), password_set, way_back (pxd keeps failing: the console is on whatever its mode, asking the password if one is set), error (the setting couldn't be read).",
        example: r#"{"mode": "password", "password_set": true, "way_back": false, "error": null}"#,
        ..EP
    },
    Ep {
        group: "SSH",
        method: "PUT",
        path: "/settings/console",
        summary: "Set the serial console: off, password or open",
        access: Access::Admin,
        body: r#"{"mode": "password", "password": "a long one"}"#,
        body_about: "mode: off (nothing but kernel messages), password (a root shell after the console password) or open (a root shell for whoever presses Enter); password (8 to 128 characters): a new console password, kept when the mode changes later. password mode needs one set. Whatever the mode, the console is the way back when NeoPDU fails to start.",
        returns: "As GET /settings/console.",
        warn: "The console is the front RJ-45 serial port: open gives a root shell to anyone who plugs into it.",
        ..EP
    },
    Ep {
        group: "SSH",
        method: "DELETE",
        path: "/settings/console/password",
        summary: "Remove the console password",
        access: Access::Admin,
        returns: "As GET /settings/console; 409 while the mode is password.",
        warn: "Without a password, the console opens without one when NeoPDU fails to start.",
        ..EP
    },
    // ---- Users and tokens
    Ep {
        group: "Users and tokens",
        path: "/users",
        summary: "All users",
        access: Access::Admin,
        returns: "Name, role (admin, operator, viewer), the outlets an operator may switch (null: all), and the two-step methods each has set up.",
        example: r#"[{"name": "admin", "role": "admin", "outlets": null, "mfa": ["totp", "passkey"]}, {"name": "ops", "role": "operator", "outlets": [4, 5], "mfa": []}]"#,
        ..EP
    },
    Ep {
        group: "Users and tokens",
        method: "POST",
        path: "/users",
        summary: "Add a user",
        access: Access::Admin,
        body: r#"{"name": "ops", "role": "operator", "outlets": [4, 5], "password": "at least 8 characters"}"#,
        body_about: "role: admin, operator (switches outlets: those listed, or all with null) or viewer (read only).",
        returns: "201 with the user.",
        warn: "Adds a user who can sign in.",
        ..EP
    },
    Ep {
        group: "Users and tokens",
        method: "PATCH",
        path: "/users/{name}",
        summary: "Change a user (or your own password)",
        about: "Admins can change anyone's role, outlets and password. Anyone can change their own password, with current_password. A password change signs that user out everywhere.",
        access: Access::SignedIn,
        params: &[path("name", "The user's name.", "ops")],
        body: r#"{"role": "viewer", "outlets": null}"#,
        body_about: "Any of role, outlets, password; current_password for your own password.",
        returns: "200 {}; 403 \"current password wrong\".",
        warn: "Changes the user.",
        ..EP
    },
    Ep {
        group: "Users and tokens",
        method: "DELETE",
        path: "/users/{name}",
        summary: "Delete a user",
        about: "Not the last admin.",
        access: Access::Admin,
        params: &[path("name", "The user's name.", "ops")],
        returns: "200.",
        warn: "Deletes the user and ends their sessions.",
        ..EP
    },
    Ep {
        group: "Users and tokens",
        method: "DELETE",
        path: "/users/{name}/mfa",
        summary: "Turn off someone's two-step sign-in",
        about: "For a user who has lost their authenticator and recovery codes: their password alone signs in again, and their sessions end. Not for yourself (that's in /auth/mfa, with your password).",
        access: Access::Admin,
        params: &[path("name", "The user's name.", "ops")],
        returns: "200.",
        warn: "Turns off the user's two-step sign-in and signs them out.",
        ..EP
    },
    Ep {
        group: "Users and tokens",
        path: "/tokens",
        summary: "All API tokens",
        access: Access::Admin,
        returns: "id, name, role, outlets, created. The secret is shown only when a token is made.",
        example: r#"[{"id": "8f3a1c2e", "name": "homeassistant", "role": "operator", "outlets": [4, 5], "created": 1796630000}]"#,
        ..EP
    },
    Ep {
        group: "Users and tokens",
        method: "POST",
        path: "/tokens",
        summary: "Make an API token",
        about: "Use it as the header Authorization: Bearer <secret>. Tokens are operators (switch the outlets listed, or all), viewers (read only), or certificate (install HTTPS certificates and nothing else).",
        access: Access::Admin,
        body: r#"{"name": "homeassistant", "role": "operator", "outlets": [4, 5]}"#,
        returns: "201 with the token and its secret (pxd_<id>_<secret>), shown this once.",
        example: r#"{"token": {"id": "8f3a1c2e", "name": "homeassistant", "role": "operator", "outlets": [4, 5], "created": 1796630000}, "secret": "pxd_8f3a1c2e_…"}"#,
        warn: "Makes a working API token.",
        ..EP
    },
    Ep {
        group: "Users and tokens",
        method: "DELETE",
        path: "/tokens/{id}",
        summary: "Revoke an API token",
        access: Access::Admin,
        params: &[path("id", "The token's id.", "8f3a1c2e")],
        returns: "200.",
        warn: "Revokes the token: whatever uses it stops working.",
        ..EP
    },
    // ---- Signing in
    Ep {
        group: "Signing in",
        path: "/setup",
        summary: "Does the PDU need its first admin? Can passkeys sign in here?",
        access: Access::Public,
        returns: "needed: no users yet (POST /setup makes the first admin); passkey_login: someone has a passkey for this address.",
        example: r#"{"needed": false, "passkey_login": true}"#,
        ..EP
    },
    Ep {
        group: "Signing in",
        method: "POST",
        path: "/setup",
        summary: "Make the first admin (first start only)",
        access: Access::Public,
        body: r#"{"username": "admin", "password": "at least 8 characters"}"#,
        returns: "The session (cookie) and the user; 400 once set up.",
        no_try: "Only on a new PDU.",
        ..EP
    },
    Ep {
        group: "Signing in",
        method: "POST",
        path: "/auth/login",
        summary: "Sign in with a password",
        about: "Needs the header X-PXD: 1. Without two-step sign-in: a session cookie. With it: a ticket for the second step (5 minutes, 5 tries). After 5 failures from an address, it's locked out for 30 s, doubling to 15 minutes.",
        access: Access::Public,
        body: r#"{"username": "admin", "password": "…"}"#,
        returns: "{\"user\", \"role\"} and a cookie; or {\"second_step\": {\"ticket\", \"methods\": [\"totp\", \"passkey\", \"recovery\"]}}; 401 wrong, 429 locked out.",
        example: r#"{"second_step": {"ticket": "9c1e…", "methods": ["totp", "recovery"]}}"#,
        no_try: "You're signed in already: it would start a new session.",
        ..EP
    },
    Ep {
        group: "Signing in",
        method: "POST",
        path: "/auth/login/code",
        summary: "Second step: an authenticator code or a recovery code",
        access: Access::Public,
        body: r#"{"ticket": "9c1e…", "code": "123456"}"#,
        returns: "The session, and recovery_left if a recovery code was used; 401 wrong, 410 the ticket has expired (sign in again).",
        no_try: "Part of signing in.",
        ..EP
    },
    Ep {
        group: "Signing in",
        method: "POST",
        path: "/auth/passkey/options",
        summary: "Start signing in with a passkey",
        about: "With a ticket: the second step. Without: signing in by passkey alone (it must check who you are: PIN or biometrics). Passkeys work only with the PDU opened by its name over HTTPS.",
        access: Access::Public,
        body: r#"{"ticket": "9c1e…"}"#,
        returns: "Options for navigator.credentials.get(), binary fields in base64url.",
        no_try: "Part of signing in.",
        ..EP
    },
    Ep {
        group: "Signing in",
        method: "POST",
        path: "/auth/passkey",
        summary: "Finish signing in with a passkey",
        access: Access::Public,
        body: r#"{"ticket": "9c1e…", "id": "…", "clientDataJSON": "…", "authenticatorData": "…", "signature": "…"}"#,
        body_about: "The passkey's answer, base64url; ticket only for the second step.",
        returns: "The session.",
        no_try: "Part of signing in.",
        ..EP
    },
    Ep {
        group: "Signing in",
        method: "POST",
        path: "/auth/logout",
        summary: "Sign out",
        access: Access::SignedIn,
        returns: "200, and the cookie cleared.",
        no_try: "It would sign you out.",
        ..EP
    },
    Ep {
        group: "Signing in",
        path: "/auth/me",
        summary: "Who am I?",
        access: Access::SignedIn,
        returns: "Your name, role and outlets (a token's name is token:<name>).",
        example: r#"{"user": "admin", "role": "admin", "outlets": null}"#,
        ..EP
    },
    // ---- Two-step sign-in
    Ep {
        group: "Two-step sign-in",
        path: "/auth/mfa",
        summary: "Your two-step sign-in",
        access: Access::User,
        returns: "status: when the authenticator app was added, your passkeys, recovery codes left; passkeys_here: the name passkeys work for at this address, or passkeys_why_not.",
        example: r#"{"status": {"totp": 1796630000, "passkeys": [{"id": "…", "name": "YubiKey", "rp": "pdu.example.com", "added": 1796630000, "used": 1796637000}], "recovery_left": 9},
 "passkeys_here": "pdu.example.com", "passkeys_why_not": null}"#,
        ..EP
    },
    Ep {
        group: "Two-step sign-in",
        method: "POST",
        path: "/auth/mfa/totp",
        summary: "Start adding an authenticator app",
        access: Access::User,
        body: r#"{"password": "…"}"#,
        returns: "secret (base32, to type in) and uri (otpauth://, for a QR code). Nothing changes until /auth/mfa/totp/confirm.",
        no_try: "Use My account, which shows the QR code.",
        ..EP
    },
    Ep {
        group: "Two-step sign-in",
        method: "POST",
        path: "/auth/mfa/totp/confirm",
        summary: "Finish adding an authenticator app",
        access: Access::User,
        body: r#"{"code": "123456"}"#,
        returns: "recovery_codes: 10 new ones if this is your first method (shown once), else null.",
        no_try: "Use My account.",
        ..EP
    },
    Ep {
        group: "Two-step sign-in",
        method: "DELETE",
        path: "/auth/mfa/totp",
        summary: "Remove your authenticator app",
        access: Access::User,
        body: r#"{"password": "…"}"#,
        returns: "200.",
        no_try: "Use My account.",
        ..EP
    },
    Ep {
        group: "Two-step sign-in",
        method: "POST",
        path: "/auth/mfa/passkeys/options",
        summary: "Start adding a passkey",
        access: Access::User,
        body: r#"{"password": "…"}"#,
        returns: "Options for navigator.credentials.create(), binary fields in base64url.",
        no_try: "Use My account: the browser makes the passkey.",
        ..EP
    },
    Ep {
        group: "Two-step sign-in",
        method: "POST",
        path: "/auth/mfa/passkeys",
        summary: "Finish adding a passkey",
        access: Access::User,
        body: r#"{"name": "YubiKey", "clientDataJSON": "…", "attestationObject": "…"}"#,
        returns: "The passkey, and recovery_codes if it's your first method.",
        no_try: "Use My account.",
        ..EP
    },
    Ep {
        group: "Two-step sign-in",
        method: "DELETE",
        path: "/auth/mfa/passkeys/{id}",
        summary: "Remove a passkey",
        access: Access::User,
        params: &[path("id", "The passkey's id, from GET /auth/mfa.", "…")],
        body: r#"{"password": "…"}"#,
        returns: "200.",
        no_try: "Use My account.",
        ..EP
    },
    Ep {
        group: "Two-step sign-in",
        method: "POST",
        path: "/auth/mfa/recovery",
        summary: "New recovery codes",
        access: Access::User,
        body: r#"{"password": "…"}"#,
        returns: "recovery_codes: 10 new ones; the old ones stop working.",
        no_try: "Use My account.",
        ..EP
    },
    // ---- This API
    Ep {
        group: "This API",
        path: "/docs",
        summary: "These descriptions",
        returns: "Every endpoint, grouped, as the API page shows them.",
        ..EP
    },
    Ep {
        group: "This API",
        path: "/openapi.json",
        summary: "OpenAPI 3.1 description",
        about: "For Postman, Insomnia, code generators and other tools.",
        returns: "An OpenAPI 3.1 document.",
        ..EP
    },
];

fn parse(s: &str) -> Value {
    if s.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.into()))
    }
}

/// `GET /api/v1/docs`.
pub fn docs(host: &str) -> Value {
    let groups: Vec<Value> = GROUPS
        .iter()
        .map(|(name, about)| {
            let eps: Vec<Value> = ENDPOINTS
                .iter()
                .filter(|e| e.group == *name)
                .map(|e| {
                    json!({
                        "method": e.method, "path": e.path, "summary": e.summary, "about": e.about,
                        "access": e.access.key(), "access_words": e.access.words(),
                        "params": e.params.iter().map(|p| json!({
                            "name": p.name, "in": if p.in_path { "path" } else { "query" },
                            "about": p.about, "example": p.example,
                        })).collect::<Vec<_>>(),
                        // As written (JSON text): parsed here, an object's keys would come out
                        // sorted, not in the order that reads best.
                        "body": (!e.body.is_empty()).then_some(e.body), "body_about": e.body_about,
                        "returns": e.returns, "example": (!e.example.is_empty()).then_some(e.example),
                        "warn": e.warn, "no_try": e.no_try,
                    })
                })
                .collect();
            json!({ "name": name, "about": about, "endpoints": eps })
        })
        .collect();
    json!({
        "base": "/api/v1",
        "host": host,
        "auth": "Scripts and integrations: make an API token (Settings, API tokens) and send it as the header Authorization: Bearer <token>. Browsers use the session cookie from signing in, and must send the header X-PXD: 1 with anything but GET (it stops other sites from making your browser act for them).",
        "errors": "Errors come as {\"error\": \"what went wrong\"}, with the status: 400 the request is wrong, 401 not signed in, 403 not allowed, 404 no such thing, 409 not now, 410 expired, 429 too many tries, 503 busy or unavailable.",
        "groups": groups,
    })
}

/// `GET /api/v1/openapi.json`.
pub fn openapi(host: &str, version: &str) -> Value {
    let mut paths = serde_json::Map::new();
    for e in ENDPOINTS {
        let description = [e.about, e.access.words()]
            .iter()
            .filter(|s| !s.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut op = json!({
            "summary": e.summary,
            "description": description,
            "tags": [e.group],
            "parameters": e.params.iter().map(|p| json!({
                "name": p.name, "in": if p.in_path { "path" } else { "query" }, "required": p.in_path,
                "description": p.about, "schema": { "type": "string" },
                "example": p.example,
            })).collect::<Vec<_>>(),
            "responses": { "default": {
                "description": e.returns,
                "content": { "application/json": { "example": parse(e.example) } },
            } },
        });
        if e.body.starts_with('(') {
            // A file, not JSON.
            op["requestBody"] = json!({
                "description": e.body_about,
                "content": { "application/octet-stream": { "schema": { "type": "string", "format": "binary" } } },
            });
        } else if !e.body.is_empty() {
            op["requestBody"] = json!({
                "description": e.body_about,
                "content": { "application/json": { "example": parse(e.body) } },
            });
        }
        if e.access == Access::Public {
            op["security"] = json!([]);
        }
        paths
            .entry(e.path.to_string())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .expect("an object")
            .insert(e.method.to_ascii_lowercase(), op);
    }
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "NeoPDU: Dominion PX replacement firmware",
            "version": version,
            "description": "The PDU's API. Every answer is JSON; errors are {\"error\": \"...\"}.",
        },
        "servers": [{ "url": format!("https://{host}/api/v1") }],
        "components": { "securitySchemes": {
            "token": { "type": "http", "scheme": "bearer", "description": "An API token: Settings, API tokens." },
        } },
        "security": [{ "token": [] }],
        "tags": GROUPS.iter().map(|(n, a)| json!({ "name": n, "description": a })).collect::<Vec<_>>(),
        "paths": paths,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// `GET /a/{}/b` from each route pattern like `("GET", ["a", n, "b"]) =>`.
    fn routes(src: &str, prefix: &str, out: &mut BTreeSet<String>) {
        for line in src
            .lines()
            .filter(|l| l.contains("=>") && l.trim_start().starts_with('('))
        {
            let mut rest = line;
            while let Some(i) = rest.find("(\"") {
                rest = &rest[i + 2..];
                let Some(q) = rest.find('"') else { break };
                let method = &rest[..q];
                let Some(after) = rest[q + 1..].strip_prefix(", [") else {
                    continue;
                };
                if !["GET", "POST", "PUT", "PATCH", "DELETE"].contains(&method) {
                    continue;
                }
                let Some(end) = after.find(']') else { break };
                let segs: Vec<&str> = after[..end].split(", ").filter(|s| !s.is_empty()).collect();
                if segs.iter().any(|s| s.contains("..") || s.contains('|')) {
                    continue;
                }
                let p: Vec<String> = segs
                    .iter()
                    .map(|s| {
                        if s.starts_with('"') {
                            s.trim_matches('"').to_string()
                        } else {
                            "{}".into()
                        }
                    })
                    .collect();
                let path = format!("{prefix}/{}", p.join("/"));
                out.insert(format!("{method} {}", path.trim_end_matches('/')));
            }
        }
    }

    #[test]
    fn every_route_is_described_and_every_description_routed() {
        let src = include_str!("api.rs");
        let (main, mfa) = src.split_once("fn mfa(").expect("the two-step sub-router");
        let mut routed = BTreeSet::new();
        routes(main, "", &mut routed);
        routes(mfa, "/auth/mfa", &mut routed);
        let described: BTreeSet<String> = ENDPOINTS
            .iter()
            .map(|e| {
                let p: Vec<&str> = e
                    .path
                    .split('/')
                    .map(|s| if s.starts_with('{') { "{}" } else { s })
                    .collect();
                format!("{} {}", e.method, p.join("/"))
            })
            .collect();
        let missing: Vec<_> = routed.difference(&described).collect();
        let stale: Vec<_> = described.difference(&routed).collect();
        assert!(
            missing.is_empty() && stale.is_empty(),
            "routes without a description: {missing:?}\ndescriptions without a route: {stale:?}"
        );
        assert_eq!(described.len(), ENDPOINTS.len(), "each described once");
    }

    #[test]
    fn examples_are_json_and_groups_known() {
        for e in ENDPOINTS {
            assert!(
                GROUPS.iter().any(|(g, _)| *g == e.group),
                "{} {}: group {}",
                e.method,
                e.path,
                e.group
            );
            for (what, s) in [("body", e.body), ("example", e.example)] {
                assert!(
                    s.is_empty()
                        || (what == "body" && s.starts_with('(') && !e.no_try.is_empty())
                        || serde_json::from_str::<Value>(s).is_ok(),
                    "{} {}: {what} isn't JSON",
                    e.method,
                    e.path
                );
            }
            for p in e.params.iter().filter(|p| p.in_path) {
                assert!(
                    e.path.contains(&format!("{{{}}}", p.name)),
                    "{}: {}",
                    e.path,
                    p.name
                );
            }
            assert!(!e.summary.is_empty() && !e.returns.is_empty(), "{}", e.path);
        }
        let o = openapi("pdu", "0.1.0");
        assert_eq!(
            o["paths"]["/outlets/{n}/actions"]["post"]["tags"][0],
            "Outlets"
        );
    }
}
