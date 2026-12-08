<p align="center">
  <img src="docs/images/banner.png" alt="NeoPDU: open firmware for Raritan Dominion PX rack PDUs" width="100%">
</p>

<p align="center">
  <a href="#licence"><img alt="Licence: MIT" src="https://img.shields.io/badge/licence-MIT-3dff74?labelColor=06120a"></a>
  <img alt="Written in Rust" src="https://img.shields.io/badge/written%20in-Rust-3dff74?labelColor=06120a&logo=rust&logoColor=white">
  <img alt="Linux 6.18" src="https://img.shields.io/badge/Linux-6.18%20LTS-3dff74?labelColor=06120a&logo=linux&logoColor=white">
  <img alt="Works with Home Assistant" src="https://img.shields.io/badge/works%20with-Home%20Assistant-3dff74?labelColor=06120a&logo=homeassistant&logoColor=white">
  <a href="https://github.com/JameZUK/NeoPDU/wiki"><img alt="Documentation: the wiki" src="https://img.shields.io/badge/docs-wiki-3dff74?labelColor=06120a"></a>
</p>

<p align="center">
  <b>A modern web interface, Home Assistant, a REST API and current security,<br>
  on rack PDUs whose own firmware stopped in 2015.</b>
</p>

<p align="center">
  <img src="docs/images/dashboard.png" alt="The NeoPDU dashboard: live power, a 24-hour chart with each outlet's share stacked, statistics and the outlets" width="820">
</p>

## Why

The first-generation Dominion PX is a well-built switched, metered PDU, and plenty of them are still in racks.
Its last firmware, 1.5.13, came out in 2015:
- it speaks TLS 1.0 with a certificate that expired in 2021;
- it runs SNMP, IPMI and an SSH server from 2013;
- every unit ships with the same HTTPS and SSH keys, and anyone can extract them from the public firmware download.

NeoPDU replaces that firmware with a current Linux kernel, one small program written in Rust and a web app. It
keeps what the hardware is good at: switching, per-outlet metering, sensors and the front panel.

## What you get

- **A web interface that's pleasant to use.** Live readings, 30 days of history for every outlet, with each
  outlet's share stacked in the PDU's chart, averages, daily totals, the trend and what a month costs. Light and dark
  themes, and it works on a phone.
- **Home Assistant, out of the box.** Each outlet shows up as a switch with power, current and energy sensors (MQTT
  discovery), and the energy dashboard just works.
- **A REST API that explains itself.** Every call is described in the web interface, and you can try it there. An
  OpenAPI file is there too.
- **Real security.** HTTPS (TLS 1.3 and 1.2) with your own certificate, which can be renewed automatically. Passkeys,
  authenticator apps, roles and API tokens. No SNMP, IPMI or telnet.
- **Outlets your way.** Groups, power-on sequencing, cycling, and "critical" outlets that can only be cycled, never
  switched off, for the network switch the PDU itself depends on.
- **Safe updates**, the kernel included. A new version runs from memory on trial for ten minutes. Keep it, or it rolls back by itself.
- **Your old settings.** The network settings carry over by themselves. Outlet names, groups, delays, thresholds
  and sensors are imported from the stock firmware's settings in one step after the install.

<table>
  <tr>
    <td><img src="docs/images/outlet.png" alt="An outlet's page: live readings, history chart and settings"></td>
    <td><img src="docs/images/api.png" alt="The built-in API reference"></td>
  </tr>
  <tr>
    <td align="center">Each outlet's readings and history</td>
    <td align="center">The API, documented in the web interface</td>
  </tr>
  <tr>
    <td><img src="docs/images/dashboard-dark.png" alt="The dashboard in dark mode"></td>
    <td align="center"><img src="docs/images/phone-outlets.png" alt="The outlets on a phone" height="300"></td>
  </tr>
  <tr>
    <td align="center">Dark mode</td>
    <td align="center">On a phone</td>
  </tr>
</table>

## Status

NeoPDU is **young**. It has run daily on one unit since December 2026, and on a second since it was installed
there with the installer.

| Model | Outlets | Status |
|---|---|---|
| DPCR8A-16 | 8, metered | **Works.** In daily use |
| DPXR20A-16 | 20 | **Works.** In daily use |
| Other first-generation PX models | | Not yet: [tell us about yours](https://github.com/JameZUK/NeoPDU/wiki/Supported-hardware) |

The newer PX2 and PX3 families are different hardware and aren't supported.

## Before you install

Installing NeoPDU **replaces Raritan's firmware**. Read
[Before you install](https://github.com/JameZUK/NeoPDU/wiki/Before-you-install) first. In short:
- the outlets stay as they are while you install, but plan for the PDU to be unreachable for a few minutes;
- you lose SNMP, IPMI, the telnet command line and Raritan's web interface;
- **there's no way back to Raritan's firmware yet** (a tool for it is planned), and a power cut in the two minutes
  the PDU writes its flash can leave it needing its flash chip reprogrammed.

## Documentation

Everything is in the **[wiki](https://github.com/JameZUK/NeoPDU/wiki)**:

| Getting started | Using it | Under the hood |
|---|---|---|
| [Supported hardware](https://github.com/JameZUK/NeoPDU/wiki/Supported-hardware) | [Outlets and groups](https://github.com/JameZUK/NeoPDU/wiki/Outlets-and-groups) | [How it works](https://github.com/JameZUK/NeoPDU/wiki/How-it-works) |
| [Before you install](https://github.com/JameZUK/NeoPDU/wiki/Before-you-install) | [Home Assistant and MQTT](https://github.com/JameZUK/NeoPDU/wiki/Home-Assistant-and-MQTT) | [Building from source](https://github.com/JameZUK/NeoPDU/wiki/Building-from-source) |
| [Installing](https://github.com/JameZUK/NeoPDU/wiki/Installing) | [The REST API](https://github.com/JameZUK/NeoPDU/wiki/The-REST-API) | [Recovery and going back to stock](https://github.com/JameZUK/NeoPDU/wiki/Recovery-and-going-back-to-stock) |
| [First start](https://github.com/JameZUK/NeoPDU/wiki/First-start) | [Security and sign-in](https://github.com/JameZUK/NeoPDU/wiki/Security-and-sign-in) | [FAQ](https://github.com/JameZUK/NeoPDU/wiki/FAQ) |

## Building it yourself

NeoPDU builds on Linux, with a Rust toolchain patched for the PDU's old ARMv4 processor and a Buildroot C
toolchain. See [Building from source](https://github.com/JameZUK/NeoPDU/wiki/Building-from-source).

You can also run the whole thing on your own computer, against simulated relay boards:

```sh
(cd web && npm ci && npm run build)
cd rust && cargo run -p pxd -- --sim --no-tls --data /tmp/neopdu-sim --www ../web/dist
```

Then open http://127.0.0.1:8080 and create the first user.

## Licence

NeoPDU's own code is under the [MIT licence](LICENSE). The Linux kernel patches and device trees are GPL-2.0,
like Linux.

NeoPDU isn't affiliated with or endorsed by Raritan or Legrand. "Raritan" and "Dominion" are their trademarks.
This repository contains nothing of Raritan's.
