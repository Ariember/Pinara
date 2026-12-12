use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use pinara_core::{
    ConnectedProbe, DeviceBackendKind, ProbeKind, ProbeSelector, ProbeUsbInterfaceKind, tr,
};
use rusb::{Device, DeviceHandle, GlobalContext, Language};

const DESCRIPTOR_TIMEOUT: Duration = Duration::from_millis(250);

/// USB Product IDs for STMicroelectronics (`VID 0x0483`) accepted by OpenOCD `interface/stlink.cfg`.
pub const STLINK_PRODUCTS: &[u16] = &[
    0x3744, 0x3748, 0x374b, 0x374d, 0x374e, 0x374f, 0x3752, 0x3753, 0x3754, 0x3755, 0x3757,
];

/// Raw interface or descriptor observation prior to composite physical-device deduplication (§5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawUsbProbeCandidate {
    pub probe_kind: ProbeKind,
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial: Option<String>,
    /// `true` when read directly from USB `iSerialNumber` string descriptor (authoritative casing).
    pub serial_from_usb_descriptor: bool,
    /// `true` when USB device descriptor explicitly declared `iSerialNumber == 0` (truly no serial).
    pub usb_confirmed_no_serial: bool,
    pub product_name: Option<String>,
    pub container_id: Option<String>,
    pub usb_topology_key: Option<String>,
    pub interfaces: Vec<ProbeUsbInterfaceKind>,
    pub associated_com_ports: Vec<String>,
}

/// Raw outcome from probing a single USB device via `rusb` prior to PnP cross-correlation (§5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RusbProbeObservation {
    Identified(RawUsbProbeCandidate),
    Unreadable {
        probe_kind: ProbeKind,
        vendor_id: u16,
        product_id: u16,
        usb_topology_key: Option<String>,
        error: String,
    },
}

/// Outcome of resolving a workspace's active debug probe against connected USB hardware (§5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeResolution {
    /// Single connected probe auto-selected, or multi-probe matched via `.pinara/local.toml`.
    Selected(ConnectedProbe),
    /// Multiple eligible probes are connected without a matching `.pinara/local.toml` choice.
    NeedsUserChoice(Vec<ConnectedProbe>),
    /// Zero matching USB debug probes are currently connected.
    NoneConnected,
    /// Multiple connected probes share the same serial number and cannot be disambiguated.
    AmbiguousDuplicateSerial,
}

#[derive(Debug, Default, Clone)]
pub struct ProbeInventory {
    pub connected: Vec<ConnectedProbe>,
    pub probes: Vec<ProbeSelector>,
    /// Errors reading identified adapters. Never offer an unreadable serial as a wildcard.
    pub warnings: Vec<(ProbeKind, String)>,
}

impl ProbeInventory {
    pub fn from_connected(
        connected: Vec<ConnectedProbe>,
        warnings: Vec<(ProbeKind, String)>,
    ) -> Self {
        let probes = connected.iter().map(|c| c.selector.clone()).collect();
        Self {
            connected,
            probes,
            warnings,
        }
    }

    pub fn has_unavailable(&self, kind: ProbeKind) -> bool {
        self.warnings
            .iter()
            .any(|(unavailable, _)| *unavailable == kind)
    }

    /// Finds the rich `ConnectedProbe` entry matching `selector` (exact raw_serial first, then `match_key`).
    pub fn find_connected(&self, selector: &ProbeSelector) -> Option<&ConnectedProbe> {
        if let Some(raw) = selector.raw_serial_str()
            && let Some(exact) = self.connected.iter().find(|c| {
                c.selector.probe_kind == selector.probe_kind
                    && c.selector.raw_serial_str() == Some(raw)
            })
        {
            return Some(exact);
        }
        let target_key = selector.match_key();
        self.connected
            .iter()
            .find(|c| c.selector.match_key() == target_key)
    }

    /// Resolve against the current list for `kind`.
    /// Prefers exact `raw_serial` match first, falling back to unique case-insensitive `match_key`
    /// so uppercased PnP or user-typed serials resolve to the connected probe's true `raw_serial`.
    pub fn select(
        &self,
        kind: ProbeKind,
        remembered: Option<&str>,
    ) -> Result<&ProbeSelector, &'static str> {
        let mut matching = self.probes.iter().filter(|p| p.probe_kind == kind);
        let first = matching.next().ok_or(tr!("devices.flash.no_probe"))?;
        if matching.next().is_none() && !self.has_unavailable(kind) {
            return Ok(first);
        }
        let serial = remembered
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(tr!("devices.flash.choose_probe"))?;

        // 1. Exact case-sensitive `raw_serial` match
        let exact: Vec<&ProbeSelector> = self
            .probes
            .iter()
            .filter(|p| p.probe_kind == kind && p.raw_serial_str() == Some(serial))
            .collect();
        if exact.len() == 1 {
            return Ok(exact[0]);
        }
        if exact.len() > 1 {
            return Err(tr!("devices.flash.duplicate_serial"));
        }

        // 2. Case-insensitive `match_key` fallback returning the probe's preserved `raw_serial`
        let ci: Vec<&ProbeSelector> = self
            .probes
            .iter()
            .filter(|p| {
                p.probe_kind == kind
                    && p.raw_serial_str()
                        .is_some_and(|sn| sn.trim().eq_ignore_ascii_case(serial))
            })
            .collect();
        match ci.as_slice() {
            [only] => Ok(*only),
            [] => Err(tr!("devices.flash.choose_probe")),
            _ => Err(tr!("devices.flash.duplicate_serial")),
        }
    }

    /// Computes which row in the Multi-Probe Picker Modal should be pre-highlighted using global
    /// user settings (`probe_serials`) as a non-binding hint without skipping workspace confirmation.
    pub fn preselected_choice_index(
        choices: &[ConnectedProbe],
        app_serials: &BTreeMap<ProbeKind, String>,
    ) -> usize {
        for (idx, choice) in choices.iter().enumerate() {
            if let Some(hint) = app_serials
                .get(&choice.selector.probe_kind)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                && choice.selector.raw_serial_str() == Some(hint)
            {
                return idx;
            }
        }
        for (idx, choice) in choices.iter().enumerate() {
            if let Some(hint) = app_serials
                .get(&choice.selector.probe_kind)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                && choice
                    .selector
                    .raw_serial_str()
                    .is_some_and(|sn| sn.trim().eq_ignore_ascii_case(hint))
            {
                return idx;
            }
        }
        0
    }

    /// Checks whether `selector` uniquely addresses a single connected physical probe for `backend`.
    /// Rejects duplicate serials, serial-less probes when `>= 2` (or unreadable) probes exist or
    /// `require_serial` is true, case-insensitive collisions on CubeProgrammer, and substring
    /// collisions on pyOCD `-u`.
    pub fn validate_unique_addressing(
        &self,
        selector: &ProbeSelector,
        backend: DeviceBackendKind,
        require_serial: bool,
    ) -> Result<(), &'static str> {
        let same_kind_count = if !self.connected.is_empty() {
            self.connected
                .iter()
                .filter(|c| c.selector.probe_kind == selector.probe_kind)
                .count()
        } else {
            self.probes
                .iter()
                .filter(|p| p.probe_kind == selector.probe_kind)
                .count()
        };

        let Some(sn) = selector.raw_serial_str() else {
            if require_serial {
                return Err(tr!("devices.flash.choose_probe"));
            }
            if same_kind_count > 1 || self.has_unavailable(selector.probe_kind) {
                return Err(tr!("devices.flash.duplicate_serial"));
            }
            return Ok(());
        };

        let probe_serials: Vec<&str> = if !self.connected.is_empty() {
            self.connected
                .iter()
                .filter(|c| c.selector.probe_kind == selector.probe_kind)
                .filter_map(|c| c.selector.raw_serial_str())
                .collect()
        } else {
            self.probes
                .iter()
                .filter(|p| p.probe_kind == selector.probe_kind)
                .filter_map(|p| p.raw_serial_str())
                .collect()
        };

        let exact_count = probe_serials.iter().filter(|&&s| s == sn).count();
        if exact_count > 1 {
            return Err(tr!("devices.flash.duplicate_serial"));
        }

        match backend {
            DeviceBackendKind::OpenOcd => Ok(()),
            DeviceBackendKind::CubeProgrammerCli => {
                let ci_count = probe_serials
                    .iter()
                    .filter(|&&s| s.trim().eq_ignore_ascii_case(sn.trim()))
                    .count();
                if ci_count > 1 {
                    Err(tr!("devices.flash.duplicate_serial"))
                } else {
                    Ok(())
                }
            }
            DeviceBackendKind::PyOcdPack => {
                let needle = sn.to_ascii_lowercase();
                let substr_count = probe_serials
                    .iter()
                    .filter(|&&s| s.to_ascii_lowercase().contains(&needle))
                    .count();
                if substr_count > 1 {
                    Err(tr!("devices.flash.duplicate_serial"))
                } else if !probe_serials.is_empty() && exact_count == 0 {
                    Err(tr!("devices.flash.no_probe"))
                } else {
                    Ok(())
                }
            }
        }
    }

    /// Returns whether `conn` can be uniquely addressed among `eligible` connected probes.
    pub fn is_choice_uniquely_addressable(
        conn: &ConnectedProbe,
        eligible: &[ConnectedProbe],
    ) -> bool {
        let Some(sn) = conn.selector.raw_serial_str() else {
            return false;
        };
        let exact_matches = eligible
            .iter()
            .filter(|other| {
                other.selector.probe_kind == conn.selector.probe_kind
                    && other.selector.raw_serial_str() == Some(sn)
            })
            .count();
        if exact_matches != 1 {
            return false;
        }
        if conn.selector.probe_kind == ProbeKind::StLink {
            let ci_matches = eligible
                .iter()
                .filter(|other| {
                    other.selector.probe_kind == ProbeKind::StLink
                        && other
                            .selector
                            .raw_serial_str()
                            .is_some_and(|osn| osn.trim().eq_ignore_ascii_case(sn.trim()))
                })
                .count();
            if ci_matches != 1 {
                return false;
            }
        }
        true
    }

    /// Implements the v0.2 §5.1 zero-friction probe resolution policy:
    /// - 1 eligible probe connected (no unreadable warnings) -> auto-selects it (ST-LINK or CMSIS-DAP);
    /// - `>= 2` eligible probes connected -> matches ONLY `<workspace>/.pinara/local.toml`; global
    ///   `app_serials` is used strictly as a picker preselection hint and NEVER bypasses workspace
    ///   confirmation. Duplicate/unaddressable serials return `AmbiguousDuplicateSerial`.
    pub fn resolve_workspace_probe(
        &self,
        legacy_pinned_kind: Option<ProbeKind>,
        local_remembered: Option<&ProbeSelector>,
        _app_serials: &BTreeMap<ProbeKind, String>,
    ) -> ProbeResolution {
        let mut eligible: Vec<ConnectedProbe> = self
            .connected
            .iter()
            .filter(|c| {
                matches!(
                    c.selector.probe_kind,
                    ProbeKind::StLink | ProbeKind::CmsisDap
                ) && legacy_pinned_kind.is_none_or(|k| c.selector.probe_kind == k)
            })
            .cloned()
            .collect();

        // Back-compat when tests/callers populated `self.probes` directly without `self.connected`.
        if eligible.is_empty() && !self.probes.is_empty() {
            eligible = self
                .probes
                .iter()
                .filter(|p| {
                    matches!(p.probe_kind, ProbeKind::StLink | ProbeKind::CmsisDap)
                        && legacy_pinned_kind.is_none_or(|k| p.probe_kind == k)
                })
                .map(|sel| ConnectedProbe {
                    selector: sel.clone(),
                    vendor_id: 0,
                    product_id: 0,
                    product_name: None,
                    container_id: None,
                    usb_topology_key: None,
                    interfaces: Vec::new(),
                    associated_com_ports: Vec::new(),
                })
                .collect();
        }

        if eligible.is_empty() {
            return ProbeResolution::NoneConnected;
        }

        if eligible.len() == 1 && !self.has_unavailable(eligible[0].selector.probe_kind) {
            return ProbeResolution::Selected(eligible.into_iter().next().unwrap());
        }

        // Workspace-local `.pinara/local.toml` remembered probe (the ONLY non-interactive selector
        // allowed when >= 2 probes or unreadable probe warnings exist).
        if let Some(pref) = local_remembered
            && let Some(pref_sn) = pref.raw_serial_str()
        {
            let exact: Vec<&ConnectedProbe> = eligible
                .iter()
                .filter(|c| {
                    c.selector.probe_kind == pref.probe_kind
                        && c.selector.raw_serial_str() == Some(pref_sn)
                })
                .collect();
            if exact.len() == 1 {
                if Self::is_choice_uniquely_addressable(exact[0], &eligible) {
                    return ProbeResolution::Selected(exact[0].clone());
                } else {
                    return ProbeResolution::AmbiguousDuplicateSerial;
                }
            }
            if exact.len() > 1 {
                return ProbeResolution::AmbiguousDuplicateSerial;
            }

            let ci: Vec<&ConnectedProbe> = eligible
                .iter()
                .filter(|c| {
                    c.selector.probe_kind == pref.probe_kind
                        && c.selector
                            .raw_serial_str()
                            .is_some_and(|sn| sn.trim().eq_ignore_ascii_case(pref_sn.trim()))
                })
                .collect();
            if ci.len() == 1 {
                return ProbeResolution::Selected(ci[0].clone());
            }
            if ci.len() > 1 {
                return ProbeResolution::AmbiguousDuplicateSerial;
            }
        }

        let usable: Vec<ConnectedProbe> = eligible
            .iter()
            .filter(|c| Self::is_choice_uniquely_addressable(c, &eligible))
            .cloned()
            .collect();
        if usable.is_empty() {
            ProbeResolution::AmbiguousDuplicateSerial
        } else {
            ProbeResolution::NeedsUserChoice(usable)
        }
    }
}

/// Pure, deterministic deduplication of composite USB interfaces (HID v1, WinUSB bulk v2,
/// CDC virtual serial, MSC U-disk) belonging to the same physical debug probe (§5.1).
///
/// Associates interfaces primarily by physical identity (`usb_topology_key` and `container_id`).
/// Never collapses distinct USB topologies or distinct PnP containers even when their serials are
/// identical or differ only in case, and always prefers USB string-descriptor `raw_serial` casing.
pub fn deduplicate_usb_probe_candidates(
    candidates: Vec<RawUsbProbeCandidate>,
) -> Vec<ConnectedProbe> {
    #[derive(Clone)]
    struct Group {
        probe_kind: ProbeKind,
        vendor_id: u16,
        product_id: u16,
        serial: Option<String>,
        serial_from_usb_descriptor: bool,
        usb_confirmed_no_serial: bool,
        product_name: Option<String>,
        container_id: Option<String>,
        usb_topology_key: Option<String>,
        interfaces: Vec<ProbeUsbInterfaceKind>,
        associated_com_ports: Vec<String>,
    }

    impl Group {
        fn from_cand(cand: RawUsbProbeCandidate, serial: Option<String>) -> Self {
            Self {
                probe_kind: cand.probe_kind,
                vendor_id: cand.vendor_id,
                product_id: cand.product_id,
                serial,
                serial_from_usb_descriptor: cand.serial_from_usb_descriptor,
                usb_confirmed_no_serial: cand.usb_confirmed_no_serial,
                product_name: cand.product_name,
                container_id: cand.container_id,
                usb_topology_key: cand.usb_topology_key,
                interfaces: cand.interfaces,
                associated_com_ports: cand.associated_com_ports,
            }
        }

        fn merge_from(&mut self, other: Group) {
            if self.vendor_id == 0 && other.vendor_id != 0 {
                self.vendor_id = other.vendor_id;
            }
            if self.product_id == 0 && other.product_id != 0 {
                self.product_id = other.product_id;
            }
            if let Some(sn) = other.serial {
                let replace = match &self.serial {
                    None => true,
                    Some(_) => other.serial_from_usb_descriptor && !self.serial_from_usb_descriptor,
                };
                if replace {
                    self.serial = Some(sn);
                    self.serial_from_usb_descriptor |= other.serial_from_usb_descriptor;
                }
            }
            self.usb_confirmed_no_serial |= other.usb_confirmed_no_serial;
            if self.container_id.is_none() {
                self.container_id = other.container_id;
            }
            if self.usb_topology_key.is_none() {
                self.usb_topology_key = other.usb_topology_key;
            }
            if is_better_product_name(self.product_name.as_deref(), other.product_name.as_deref()) {
                self.product_name = other.product_name;
            }
            for iface in other.interfaces {
                if !self.interfaces.contains(&iface) {
                    self.interfaces.push(iface);
                }
            }
            for port in other.associated_com_ports {
                if !self
                    .associated_com_ports
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(&port))
                {
                    self.associated_com_ports.push(port);
                }
            }
        }
    }

    let clean_container = |cid: Option<String>| -> Option<String> {
        let s = cid?.trim().to_ascii_lowercase();
        if s.is_empty()
            || s == "{00000000-0000-0000-ffff-ffffffffffff}"
            || s == "{00000000-0000-0000-0000-000000000000}"
        {
            None
        } else {
            Some(s)
        }
    };
    let clean_topology = |top: Option<String>| -> Option<String> {
        let s = top?.trim().to_owned();
        (!s.is_empty()).then_some(s)
    };

    let mut normalized: Vec<(RawUsbProbeCandidate, Option<String>)> = candidates
        .into_iter()
        .map(|mut c| {
            c.container_id = clean_container(c.container_id);
            c.usb_topology_key = clean_topology(c.usb_topology_key);
            let sn = c
                .serial
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned);
            (c, sn)
        })
        .collect();

    // Deterministic canonical ordering completely independent of OS enumeration order.
    normalized.sort_by(|(a, a_sn), (b, b_sn)| {
        (
            !a.serial_from_usb_descriptor,
            a.probe_kind,
            a.usb_topology_key.as_deref().unwrap_or(""),
            a.container_id.as_deref().unwrap_or(""),
            a_sn.is_none(),
            a_sn.as_deref().unwrap_or(""),
            a.vendor_id,
            a.product_id,
        )
            .cmp(&(
                !b.serial_from_usb_descriptor,
                b.probe_kind,
                b.usb_topology_key.as_deref().unwrap_or(""),
                b.container_id.as_deref().unwrap_or(""),
                b_sn.is_none(),
                b_sn.as_deref().unwrap_or(""),
                b.vendor_id,
                b.product_id,
            ))
    });

    // Stage 1: Group strictly by physical identity within USB topology vs OS PnP container.
    let mut topo_groups: Vec<Group> = Vec::new();
    let mut pnp_groups: Vec<Group> = Vec::new();
    let mut unanchored: Vec<Group> = Vec::new();

    for (cand, sn) in normalized {
        let incoming = Group::from_cand(cand, sn);
        if let Some(topo) = &incoming.usb_topology_key {
            if let Some(existing) = topo_groups.iter_mut().find(|g| {
                g.probe_kind == incoming.probe_kind
                    && g.usb_topology_key.as_deref() == Some(topo.as_str())
                    && !(g.container_id.is_some()
                        && incoming.container_id.is_some()
                        && g.container_id != incoming.container_id)
            }) {
                existing.merge_from(incoming);
            } else {
                topo_groups.push(incoming);
            }
        } else if let Some(cid) = &incoming.container_id {
            if let Some(existing) = pnp_groups.iter_mut().find(|g| {
                g.probe_kind == incoming.probe_kind
                    && g.container_id.as_deref() == Some(cid.as_str())
            }) {
                existing.merge_from(incoming);
            } else {
                pnp_groups.push(incoming);
            }
        } else {
            unanchored.push(incoming);
        }
    }

    // Stage 2: Cross-link PnP container groups onto USB-descriptor topology groups ONLY when the
    // association is unambiguous (1-to-1), never merging distinct topologies or distinct containers.
    let mut unlinked_pnp: Vec<Group> = Vec::new();
    for pnp in pnp_groups {
        if let Some(p_sn) = &pnp.serial {
            let p_ci = p_sn.trim().to_ascii_lowercase();
            let matching_topos: Vec<usize> = topo_groups
                .iter()
                .enumerate()
                .filter(|(_, t)| {
                    t.probe_kind == pnp.probe_kind
                        && t.container_id.is_none()
                        && t.serial
                            .as_deref()
                            .is_some_and(|ts| ts.trim().eq_ignore_ascii_case(&p_ci))
                })
                .map(|(i, _)| i)
                .collect();
            let total_topos_same_ci = topo_groups
                .iter()
                .filter(|t| {
                    t.probe_kind == pnp.probe_kind
                        && t.serial
                            .as_deref()
                            .is_some_and(|ts| ts.trim().eq_ignore_ascii_case(&p_ci))
                })
                .count();
            if total_topos_same_ci == 1 && matching_topos.len() == 1 {
                topo_groups[matching_topos[0]].merge_from(pnp);
            } else if total_topos_same_ci == 0 {
                // Physical probe visible only in OS PnP (e.g., rusb open failed or unavailable).
                unlinked_pnp.push(pnp);
            } else {
                // Multiple USB-descriptor physical topologies share this case-insensitive serial
                // (e.g. two clones or case-only serial siblings). Keep unlinked only if PnP saw MORE
                // physical containers than rusb saw topologies.
                unlinked_pnp.push(pnp);
            }
        } else {
            // Serial-less PnP record (e.g. ST-LINK/V2 `6&18E6232A&3&1`): enrich ONLY if there is
            // strictly 1 USB topology group of the same (probe_kind, vid, pid) and no other PnP container.
            let matching_topos: Vec<usize> = topo_groups
                .iter()
                .enumerate()
                .filter(|(_, t)| {
                    t.probe_kind == pnp.probe_kind
                        && t.vendor_id == pnp.vendor_id
                        && t.product_id == pnp.product_id
                        && t.container_id.is_none()
                })
                .map(|(i, _)| i)
                .collect();
            let total_topos_vid_pid = topo_groups
                .iter()
                .filter(|t| {
                    t.probe_kind == pnp.probe_kind
                        && t.vendor_id == pnp.vendor_id
                        && t.product_id == pnp.product_id
                })
                .count();
            if total_topos_vid_pid == 1 && matching_topos.len() == 1 {
                topo_groups[matching_topos[0]].merge_from(pnp);
            } else if !pnp.usb_confirmed_no_serial && pnp.probe_kind == ProbeKind::StLink {
                // ST-LINK binary serials require USB descriptor read; omit incomplete PnP shadow.
                continue;
            } else {
                unlinked_pnp.push(pnp);
            }
        }
    }

    // Reconcile unlinked PnP containers when multiple topologies share a case-insensitive serial:
    // keep excess PnP containers only beyond the count already represented by `topo_groups`.
    let mut final_groups = topo_groups;
    let mut pnp_by_ci: BTreeMap<(ProbeKind, String), Vec<Group>> = BTreeMap::new();
    for pnp in unlinked_pnp {
        if let Some(sn) = &pnp.serial {
            pnp_by_ci
                .entry((pnp.probe_kind, sn.trim().to_ascii_lowercase()))
                .or_default()
                .push(pnp);
        } else {
            final_groups.push(pnp);
        }
    }
    for ((kind, ci_sn), pnps) in pnp_by_ci {
        let covered_by_topo = final_groups
            .iter()
            .filter(|g| {
                g.probe_kind == kind
                    && g.usb_topology_key.is_some()
                    && g.serial
                        .as_deref()
                        .is_some_and(|s| s.trim().eq_ignore_ascii_case(&ci_sn))
            })
            .count();
        for pnp in pnps.into_iter().skip(covered_by_topo) {
            final_groups.push(pnp);
        }
    }

    for g in unanchored {
        if g.serial.is_none() && !g.usb_confirmed_no_serial && g.probe_kind == ProbeKind::StLink {
            continue;
        }
        final_groups.push(g);
    }

    let mut result = Vec::with_capacity(final_groups.len());
    for mut g in final_groups {
        g.interfaces.sort();
        g.associated_com_ports.sort();
        let selector = match g.serial {
            Some(sn) => ProbeSelector::with_serial(g.probe_kind, sn),
            None => ProbeSelector::any(g.probe_kind),
        };
        if selector.validate().is_ok() {
            result.push(ConnectedProbe {
                selector,
                vendor_id: g.vendor_id,
                product_id: g.product_id,
                product_name: g.product_name,
                container_id: g.container_id,
                usb_topology_key: g.usb_topology_key,
                interfaces: g.interfaces,
                associated_com_ports: g.associated_com_ports,
            });
        }
    }

    result.sort_by(|a, b| {
        (
            a.selector.probe_kind,
            a.selector.match_key(),
            a.selector.raw_serial_str().unwrap_or(""),
            a.usb_topology_key.as_deref().unwrap_or(""),
            a.container_id.as_deref().unwrap_or(""),
            a.vendor_id,
            a.product_id,
        )
            .cmp(&(
                b.selector.probe_kind,
                b.selector.match_key(),
                b.selector.raw_serial_str().unwrap_or(""),
                b.usb_topology_key.as_deref().unwrap_or(""),
                b.container_id.as_deref().unwrap_or(""),
                b.vendor_id,
                b.product_id,
            ))
    });
    result
}

fn is_better_product_name(current: Option<&str>, incoming: Option<&str>) -> bool {
    let Some(inc) = incoming.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(cur) = current.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let is_generic = |s: &str| {
        let lower = s.to_ascii_lowercase();
        lower.contains("usb input device")
            || lower.contains("usb composite device")
            || lower.contains("hid-compliant")
            || lower == "usb 输入设备"
            || lower == "usb 复合设备"
    };
    is_generic(cur) && !is_generic(inc)
}

/// Cheap attachment check for the visible device panel. Never open USB handles
/// or request serial strings while the set of ST-LINK devices is unchanged.
pub async fn stlink_usb_addresses() -> Result<Vec<(u8, u8, u16)>, String> {
    let job = tokio::task::spawn_blocking(|| {
        let mut devices = Vec::new();
        for device in rusb::devices()?.iter() {
            if let Ok(desc) = device.device_descriptor()
                && desc.vendor_id() == 0x0483
                && STLINK_PRODUCTS.contains(&desc.product_id())
            {
                devices.push((device.bus_number(), device.address(), desc.product_id()));
            }
        }
        devices.sort_unstable();
        Ok::<_, rusb::Error>(devices)
    });
    tokio::time::timeout(Duration::from_secs(10), job)
        .await
        .map_err(|_| tr!("engine.flash.usb_enumeration_timeout").to_owned())?
        .map_err(|err| err.to_string())?
        .map_err(|err| err.to_string())
}

/// Only reads standard USB descriptors and read-only OS PnP properties.
/// Never issues a debug-protocol (SWD/JTAG) command or touches target MCU state (§5.1).
pub async fn enumerate_probes() -> Result<ProbeInventory, String> {
    let (reply, receive) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let result = discover(|| reply.is_closed());
        let _ = reply.send(result);
    });
    tokio::time::timeout(Duration::from_secs(10), receive)
        .await
        .map_err(|_| tr!("engine.flash.usb_enumeration_timeout").to_owned())?
        .map_err(|err| err.to_string())?
}

/// Reconciles OS PnP candidates with `rusb` USB descriptor observations into a `ProbeInventory`.
///
/// Never suppresses an unreadable USB probe warning merely because a *different* probe of the same
/// `(vendor_id, product_id)` had a PnP serial; warning suppression is strictly disallowed whenever
/// the total physical USB device count exceeds uniquely identified HID-only PnP devices.
pub fn reconcile_usb_discovery(
    pnp_candidates: Vec<RawUsbProbeCandidate>,
    rusb_observations: Vec<RusbProbeObservation>,
) -> ProbeInventory {
    let mut warnings = Vec::new();
    let mut rusb_counts: BTreeMap<(ProbeKind, u16, u16), usize> = BTreeMap::new();
    for obs in &rusb_observations {
        let key = match obs {
            RusbProbeObservation::Identified(c) => (c.probe_kind, c.vendor_id, c.product_id),
            RusbProbeObservation::Unreadable {
                probe_kind,
                vendor_id,
                product_id,
                ..
            } => (*probe_kind, *vendor_id, *product_id),
        };
        *rusb_counts.entry(key).or_insert(0) += 1;
    }

    let mut raw_candidates = pnp_candidates;
    // Count distinct physical PnP containers bearing valid serials per (kind, vid, pid).
    let mut pnp_hid_only_serial_containers: BTreeMap<(ProbeKind, u16, u16), BTreeSet<String>> =
        BTreeMap::new();
    for c in &raw_candidates {
        if let Some(sn) = c.serial.as_deref().filter(|s| !s.trim().is_empty())
            && c.probe_kind == ProbeKind::CmsisDap
            && c.interfaces == [ProbeUsbInterfaceKind::HidV1]
        {
            let phys_key = c
                .container_id
                .as_deref()
                .map(|cid| cid.trim().to_ascii_lowercase())
                .filter(|cid| !cid.is_empty())
                .unwrap_or_else(|| format!("sn:{}", sn.trim().to_ascii_lowercase()));
            pnp_hid_only_serial_containers
                .entry((c.probe_kind, c.vendor_id, c.product_id))
                .or_default()
                .insert(phys_key);
        }
    }

    for obs in rusb_observations {
        match obs {
            RusbProbeObservation::Identified(cand) => {
                if let Some(sn) = &cand.serial
                    && ProbeSelector::with_serial(cand.probe_kind, sn.clone())
                        .validate()
                        .is_err()
                {
                    warnings.push((
                        cand.probe_kind,
                        tr!("core.flash.err_probe_serial_control_char").to_owned(),
                    ));
                } else {
                    raw_candidates.push(cand);
                }
            }
            RusbProbeObservation::Unreadable {
                probe_kind,
                vendor_id,
                product_id,
                usb_topology_key,
                error,
            } => {
                let key = (probe_kind, vendor_id, product_id);
                let total_rusb = rusb_counts.get(&key).copied().unwrap_or(1);
                let hid_pnp_count = pnp_hid_only_serial_containers
                    .get(&key)
                    .map_or(0, BTreeSet::len);
                // Only a single pure HID v1 CMSIS-DAP locked by OS hidusb with a 1-to-1 PnP serial
                // can omit a libusb warning; ST-LINK or any multi-device VID/PID MUST emit a warning
                // so a second unreadable same-VID/PID probe is never hidden.
                let safely_covered =
                    probe_kind == ProbeKind::CmsisDap && total_rusb == 1 && hid_pnp_count == 1;
                if !safely_covered {
                    let topo_suffix = usb_topology_key
                        .as_deref()
                        .map(|t| format!(" ({t})"))
                        .unwrap_or_default();
                    warnings.push((
                        probe_kind,
                        format!("USB {vendor_id:04X}:{product_id:04X}{topo_suffix} · {error}"),
                    ));
                }
            }
        }
    }

    let connected = deduplicate_usb_probe_candidates(raw_candidates);
    ProbeInventory::from_connected(connected, warnings)
}

fn discover(cancelled: impl Fn() -> bool) -> Result<ProbeInventory, String> {
    let mut pnp_candidates = Vec::new();

    #[cfg(windows)]
    {
        pnp_candidates.extend(collect_windows_pnp_candidates(&cancelled));
    }

    let pnp_dap_vid_pids: BTreeSet<(u16, u16)> = pnp_candidates
        .iter()
        .filter(|c| c.probe_kind == ProbeKind::CmsisDap && c.vendor_id != 0)
        .map(|c| (c.vendor_id, c.product_id))
        .collect();

    let mut rusb_observations = Vec::new();
    match rusb::devices() {
        Ok(devices) => {
            for device in devices.iter() {
                if cancelled() {
                    break;
                }
                let descriptor = match device.device_descriptor() {
                    Ok(descriptor) => descriptor,
                    Err(rusb::Error::NoDevice) => continue,
                    Err(err) => return Err(err.to_string()),
                };
                let vid = descriptor.vendor_id();
                let pid = descriptor.product_id();
                let stlink = vid == 0x0483 && STLINK_PRODUCTS.contains(&pid);
                let known_dap = !stlink
                    && ((vid == 0x0d28 && pid == 0x0204) || pnp_dap_vid_pids.contains(&(vid, pid)));
                match identify_rusb(&device, &descriptor, stlink, known_dap) {
                    Ok(Some(cand)) => {
                        rusb_observations.push(RusbProbeObservation::Identified(cand));
                    }
                    Ok(None) | Err(rusb::Error::NoDevice) => {}
                    Err(err) => {
                        let kind = if stlink {
                            ProbeKind::StLink
                        } else {
                            ProbeKind::CmsisDap
                        };
                        rusb_observations.push(RusbProbeObservation::Unreadable {
                            probe_kind: kind,
                            vendor_id: vid,
                            product_id: pid,
                            usb_topology_key: Some(build_usb_topology_key(&device)),
                            error: err.to_string(),
                        });
                    }
                }
            }
        }
        Err(err) if pnp_candidates.is_empty() => return Err(err.to_string()),
        Err(err) => {
            tracing::debug!("rusb enumeration warning (falling back to OS PnP): {err}");
        }
    }

    Ok(reconcile_usb_discovery(pnp_candidates, rusb_observations))
}

fn identify_rusb(
    device: &Device<GlobalContext>,
    descriptor: &rusb::DeviceDescriptor,
    stlink: bool,
    known_dap: bool,
) -> rusb::Result<Option<RawUsbProbeCandidate>> {
    let mut string_indices = Vec::new();
    let mut interfaces = Vec::new();

    if let Ok(config) = device.active_config_descriptor() {
        let mut has_dap_candidate_iface = false;
        for iface in config.interfaces() {
            for desc in iface.descriptors() {
                match desc.class_code() {
                    0x03 => {
                        interfaces.push(ProbeUsbInterfaceKind::HidV1);
                        if desc.sub_class_code() == 0 {
                            has_dap_candidate_iface = true;
                        }
                    }
                    0xFF => {
                        if stlink {
                            interfaces.push(ProbeUsbInterfaceKind::VendorStLink);
                        } else {
                            interfaces.push(ProbeUsbInterfaceKind::WinUsbBulkV2);
                            has_dap_candidate_iface = true;
                        }
                    }
                    0x02 | 0x0A => interfaces.push(ProbeUsbInterfaceKind::CdcSerial),
                    0x08 => interfaces.push(ProbeUsbInterfaceKind::MassStorage),
                    _ => {}
                }
                if !stlink && let Some(idx) = desc.description_string_index() {
                    string_indices.push(idx);
                }
            }
        }
        if !stlink && !has_dap_candidate_iface {
            return Ok(None);
        }
    } else if !stlink {
        return Ok(None);
    }

    if let Some(prod_idx) = descriptor.product_string_index() {
        string_indices.push(prod_idx);
    }

    let handle = match device.open() {
        Ok(handle) => handle,
        Err(_) if !stlink && !known_dap => return Ok(None),
        Err(err) => return Err(err),
    };
    let language = match handle.read_languages(DESCRIPTOR_TIMEOUT) {
        Ok(languages) => languages.first().copied(),
        Err(_) if !stlink && !known_dap => return Ok(None),
        Err(err) => return Err(err),
    };

    let product_name = match (descriptor.product_string_index(), language) {
        (Some(idx), Some(lang)) => handle
            .read_string_descriptor(lang, idx, DESCRIPTOR_TIMEOUT)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        _ => None,
    };

    let kind = if stlink {
        ProbeKind::StLink
    } else if language.is_some_and(|lang| {
        string_indices
            .iter()
            .any(|&index| is_dap_string(&handle, lang, index))
    }) {
        ProbeKind::CmsisDap
    } else {
        return Ok(None);
    };

    let usb_confirmed_no_serial = descriptor.serial_number_string_index().is_none();
    let serial = match (descriptor.serial_number_string_index(), language) {
        (Some(index), Some(lang)) => Some(decode_usb_serial(
            kind,
            handle.read_string_descriptor(lang, index, DESCRIPTOR_TIMEOUT)?,
        )),
        (None, _) => None,
        (Some(_), None) => return Err(rusb::Error::BadDescriptor),
    };

    let usb_topology_key = build_usb_topology_key(device);

    Ok(Some(RawUsbProbeCandidate {
        probe_kind: kind,
        vendor_id: descriptor.vendor_id(),
        product_id: descriptor.product_id(),
        serial,
        serial_from_usb_descriptor: true,
        usb_confirmed_no_serial,
        product_name,
        container_id: None,
        usb_topology_key: Some(usb_topology_key),
        interfaces,
        associated_com_ports: Vec::new(),
    }))
}

fn build_usb_topology_key(device: &Device<GlobalContext>) -> String {
    let bus = device.bus_number();
    if let Ok(ports) = device.port_numbers()
        && !ports.is_empty()
    {
        let chain = ports
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(".");
        return format!("bus{bus}:{chain}");
    }
    format!("bus{bus}:addr{}", device.address())
}

fn is_dap_string(handle: &DeviceHandle<GlobalContext>, lang: Language, index: u8) -> bool {
    handle
        .read_string_descriptor(lang, index, DESCRIPTOR_TIMEOUT)
        .is_ok_and(|s| {
            let name = s.to_ascii_lowercase();
            name.contains("cmsis-dap") || name.contains("daplink")
        })
}

/// Decodes older ST-LINK/V2 12-UTF16-unit binary serials into 24-hex chars while preserving
/// ASCII serials (especially mixed-case CMSIS-DAP / DAPLink serials) verbatim (§5.1).
pub fn decode_usb_serial(kind: ProbeKind, serial: String) -> String {
    if kind == ProbeKind::StLink
        && serial.encode_utf16().count() == 12
        && serial.chars().any(|c| !c.is_ascii_hexdigit())
    {
        return serial
            .encode_utf16()
            .map(|unit| format!("{:02X}", unit as u8))
            .collect();
    }
    if kind == ProbeKind::CmsisDap {
        serial
    } else {
        serial.trim().to_owned()
    }
}

#[cfg(windows)]
fn collect_windows_pnp_candidates(cancelled: &impl Fn() -> bool) -> Vec<RawUsbProbeCandidate> {
    use std::mem::{size_of, size_of_val, zeroed};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;

    const SPDRP_BASE_CONTAINERID_PROP: u32 = 0x0000_0024;

    struct DevInfoGuard(HDEVINFO);
    impl Drop for DevInfoGuard {
        fn drop(&mut self) {
            unsafe {
                SetupDiDestroyDeviceInfoList(self.0);
            }
        }
    }

    struct PnpRow {
        instance_id: String,
        friendly_name: Option<String>,
        device_desc: Option<String>,
        container_id: Option<String>,
        com_port: Option<String>,
    }

    let set = unsafe {
        SetupDiGetClassDevsW(null(), null(), null_mut(), DIGCF_ALLCLASSES | DIGCF_PRESENT)
    };
    if set == INVALID_HANDLE_VALUE as isize {
        return Vec::new();
    }
    let set = DevInfoGuard(set);

    let read_prop = |dev: &SP_DEVINFO_DATA, prop: u32| -> Option<String> {
        let mut buf = [0u16; 512];
        let ok = unsafe {
            SetupDiGetDeviceRegistryPropertyW(
                set.0,
                dev,
                prop,
                null_mut(),
                buf.as_mut_ptr().cast(),
                size_of_val(&buf) as u32,
                null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }
        let len = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]).trim().to_owned();
        (!s.is_empty()).then_some(s)
    };

    let mut rows = Vec::new();
    for index in 0.. {
        if cancelled() {
            return Vec::new();
        }
        let mut dev = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..unsafe { zeroed() }
        };
        if unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut dev) } == 0 {
            break;
        }
        let mut id_buf = [0u16; 512];
        if unsafe {
            SetupDiGetDeviceInstanceIdW(
                set.0,
                &dev,
                id_buf.as_mut_ptr(),
                id_buf.len() as u32,
                null_mut(),
            )
        } == 0
        {
            continue;
        }
        let len = id_buf.iter().position(|&u| u == 0).unwrap_or(id_buf.len());
        let instance_id = String::from_utf16_lossy(&id_buf[..len]);
        let upper_id = instance_id.to_ascii_uppercase();
        if !upper_id.starts_with("USB\\")
            && !upper_id.starts_with("HID\\")
            && !upper_id.starts_with("USBSTOR\\")
        {
            continue;
        }

        let friendly_name = read_prop(&dev, SPDRP_FRIENDLYNAME);
        let device_desc = read_prop(&dev, SPDRP_DEVICEDESC);
        let container_id = read_prop(&dev, SPDRP_BASE_CONTAINERID_PROP);
        let com_port = friendly_name
            .as_deref()
            .and_then(extract_com_port_from_friendly_name);

        rows.push(PnpRow {
            instance_id,
            friendly_name,
            device_desc,
            container_id,
            com_port,
        });
    }

    // Collect container_id -> associated COM ports & sibling interfaces
    let mut container_coms: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut container_ifaces: BTreeMap<String, Vec<ProbeUsbInterfaceKind>> = BTreeMap::new();
    let mut container_root_serial: BTreeMap<String, (u16, u16, Option<String>)> = BTreeMap::new();

    for row in &rows {
        let Some(cid) = row
            .container_id
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| {
                !s.is_empty()
                    && s != "{00000000-0000-0000-ffff-ffffffffffff}"
                    && s != "{00000000-0000-0000-0000-000000000000}"
            })
        else {
            continue;
        };

        if let Some(com) = &row.com_port {
            let list = container_coms.entry(cid.clone()).or_default();
            if !list.iter().any(|p| p.eq_ignore_ascii_case(com)) {
                list.push(com.clone());
            }
            let ifaces = container_ifaces.entry(cid.clone()).or_default();
            if !ifaces.contains(&ProbeUsbInterfaceKind::CdcSerial) {
                ifaces.push(ProbeUsbInterfaceKind::CdcSerial);
            }
        }
        let upper = row.instance_id.to_ascii_uppercase();
        if upper.starts_with("HID\\") {
            let ifaces = container_ifaces.entry(cid.clone()).or_default();
            if !ifaces.contains(&ProbeUsbInterfaceKind::HidV1) {
                ifaces.push(ProbeUsbInterfaceKind::HidV1);
            }
        } else if upper.starts_with("USBSTOR\\") {
            let ifaces = container_ifaces.entry(cid.clone()).or_default();
            if !ifaces.contains(&ProbeUsbInterfaceKind::MassStorage) {
                ifaces.push(ProbeUsbInterfaceKind::MassStorage);
            }
        } else if upper.starts_with("USB\\VID_")
            && !upper.contains("&MI_")
            && let Some((vid, pid, serial)) = parse_pnp_usb_instance_id(&row.instance_id)
        {
            container_root_serial.insert(cid, (vid, pid, serial));
        }
    }

    let mut out = Vec::new();
    for row in rows {
        let Some((mut vid, mut pid, mut pnp_serial)) = parse_pnp_usb_instance_id(&row.instance_id)
        else {
            continue;
        };
        let cid_norm = row
            .container_id
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| {
                !s.is_empty()
                    && s != "{00000000-0000-0000-ffff-ffffffffffff}"
                    && s != "{00000000-0000-0000-0000-000000000000}"
            });
        if let Some(cid) = &cid_norm
            && let Some((r_vid, r_pid, r_sn)) = container_root_serial.get(cid)
        {
            if vid == 0 {
                vid = *r_vid;
            }
            if pid == 0 {
                pid = *r_pid;
            }
            if pnp_serial.is_none() {
                pnp_serial = r_sn.clone();
            }
        }

        let is_stlink = vid == 0x0483 && STLINK_PRODUCTS.contains(&pid);
        let label_blob = format!(
            "{} {}",
            row.friendly_name.as_deref().unwrap_or(""),
            row.device_desc.as_deref().unwrap_or("")
        )
        .to_ascii_lowercase();
        let is_dap = !is_stlink
            && (label_blob.contains("cmsis-dap")
                || label_blob.contains("daplink")
                || (vid == 0x0d28 && pid == 0x0204));

        if !is_stlink && !is_dap {
            continue;
        }

        let probe_kind = if is_stlink {
            ProbeKind::StLink
        } else {
            ProbeKind::CmsisDap
        };

        let mut interfaces = cid_norm
            .as_ref()
            .and_then(|c| container_ifaces.get(c))
            .cloned()
            .unwrap_or_default();
        let upper = row.instance_id.to_ascii_uppercase();
        if upper.starts_with("HID\\") && !interfaces.contains(&ProbeUsbInterfaceKind::HidV1) {
            interfaces.push(ProbeUsbInterfaceKind::HidV1);
        } else if upper.starts_with("USB\\") {
            let role = if is_stlink {
                ProbeUsbInterfaceKind::VendorStLink
            } else {
                ProbeUsbInterfaceKind::WinUsbBulkV2
            };
            if !interfaces.contains(&role) {
                interfaces.push(role);
            }
        }

        let associated_com_ports = cid_norm
            .as_ref()
            .and_then(|c| container_coms.get(c))
            .cloned()
            .unwrap_or_default();

        let product_name = row
            .friendly_name
            .filter(|n| extract_com_port_from_friendly_name(n).is_none())
            .or(row.device_desc);

        out.push(RawUsbProbeCandidate {
            probe_kind,
            vendor_id: vid,
            product_id: pid,
            serial: pnp_serial,
            serial_from_usb_descriptor: false,
            usb_confirmed_no_serial: false,
            product_name,
            container_id: cid_norm,
            usb_topology_key: None,
            interfaces,
            associated_com_ports,
        });
    }
    out
}

#[cfg(any(windows, test))]
pub(crate) fn parse_pnp_usb_instance_id(instance_id: &str) -> Option<(u16, u16, Option<String>)> {
    let mut parts = instance_id.split('\\');
    let bus = parts.next()?.to_ascii_uppercase();
    if bus != "USB" && bus != "HID" {
        return None;
    }
    let hw = parts.next()?;
    let tail = parts.next().unwrap_or("");
    let upper_hw = hw.to_ascii_uppercase();
    let vid_pos = upper_hw.find("VID_")?;
    let pid_pos = upper_hw.find("PID_")?;
    let vid = u16::from_str_radix(upper_hw.get(vid_pos + 4..vid_pos + 8)?, 16).ok()?;
    let pid = u16::from_str_radix(upper_hw.get(pid_pos + 4..pid_pos + 8)?, 16).ok()?;
    // On `&MI_xx` child functions or Windows-generated port IDs (`6&18E6232A&3&1`), `tail` contains `&`.
    let serial = (!upper_hw.contains("&MI_") && !tail.is_empty() && !tail.contains('&'))
        .then(|| tail.to_string());
    Some((vid, pid, serial))
}

#[cfg(any(windows, test))]
pub(crate) fn extract_com_port_from_friendly_name(name: &str) -> Option<String> {
    let upper = name.to_ascii_uppercase();
    let start = upper.rfind("(COM")?;
    let rest = &upper[start + 4..];
    let end = rest.find(')')?;
    let digits = &rest[..end];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(format!("COM{digits}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicates_composite_daplink_hid_winusb_cdc_msc_and_preserves_mixed_case_raw_serial() {
        let cid = Some("{8b55d1a0-1234-4abc-9def-001122334455}".to_string());
        let candidates = vec![
            // Windows PnP HID v1 child (uppercased PnP parent serial)
            RawUsbProbeCandidate {
                probe_kind: ProbeKind::CmsisDap,
                vendor_id: 0x0d28,
                product_id: 0x0204,
                serial: Some("07000001066EFF57DAP-AB".into()),
                serial_from_usb_descriptor: false,
                usb_confirmed_no_serial: false,
                product_name: Some("USB Input Device".into()),
                container_id: cid.clone(),
                usb_topology_key: None,
                interfaces: vec![ProbeUsbInterfaceKind::HidV1],
                associated_com_ports: vec!["COM7".into()],
            },
            // Windows PnP WinUSB bulk v2 child
            RawUsbProbeCandidate {
                probe_kind: ProbeKind::CmsisDap,
                vendor_id: 0x0d28,
                product_id: 0x0204,
                serial: None,
                serial_from_usb_descriptor: false,
                usb_confirmed_no_serial: false,
                product_name: Some("CMSIS-DAP v2 Interface".into()),
                container_id: cid.clone(),
                usb_topology_key: None,
                interfaces: vec![
                    ProbeUsbInterfaceKind::WinUsbBulkV2,
                    ProbeUsbInterfaceKind::CdcSerial,
                    ProbeUsbInterfaceKind::MassStorage,
                ],
                associated_com_ports: vec!["COM7".into()],
            },
            // rusb USB string descriptor read with exact mixed-case serial
            RawUsbProbeCandidate {
                probe_kind: ProbeKind::CmsisDap,
                vendor_id: 0x0d28,
                product_id: 0x0204,
                serial: Some("07000001066eff57Dap-aB".into()),
                serial_from_usb_descriptor: true,
                usb_confirmed_no_serial: false,
                product_name: Some("DAPLink CMSIS-DAP".into()),
                container_id: None,
                usb_topology_key: Some("bus1:2.4".into()),
                interfaces: vec![
                    ProbeUsbInterfaceKind::HidV1,
                    ProbeUsbInterfaceKind::WinUsbBulkV2,
                ],
                associated_com_ports: Vec::new(),
            },
            // Second distinct physical ST-LINK/V2 on the same host
            RawUsbProbeCandidate {
                probe_kind: ProbeKind::StLink,
                vendor_id: 0x0483,
                product_id: 0x3748,
                serial: None,
                serial_from_usb_descriptor: false,
                usb_confirmed_no_serial: false,
                product_name: Some("STM32 STLink".into()),
                container_id: Some("{99999999-1111-2222-3333-444444444444}".into()),
                usb_topology_key: None,
                interfaces: vec![ProbeUsbInterfaceKind::VendorStLink],
                associated_com_ports: Vec::new(),
            },
            RawUsbProbeCandidate {
                probe_kind: ProbeKind::StLink,
                vendor_id: 0x0483,
                product_id: 0x3748,
                serial: Some("37FF71064E57343680D91143".into()),
                serial_from_usb_descriptor: true,
                usb_confirmed_no_serial: false,
                product_name: Some("STM32 STLink".into()),
                container_id: None,
                usb_topology_key: Some("bus1:3".into()),
                interfaces: vec![ProbeUsbInterfaceKind::VendorStLink],
                associated_com_ports: Vec::new(),
            },
        ];

        let deduped = deduplicate_usb_probe_candidates(candidates);
        assert_eq!(
            deduped.len(),
            2,
            "must collapse 5 composite nodes into 2 physical probes"
        );

        let stlink = deduped
            .iter()
            .find(|p| p.selector.probe_kind == ProbeKind::StLink)
            .unwrap();
        assert_eq!(
            stlink.selector.raw_serial_str(),
            Some("37FF71064E57343680D91143")
        );

        let dap = deduped
            .iter()
            .find(|p| p.selector.probe_kind == ProbeKind::CmsisDap)
            .unwrap();
        assert_eq!(
            dap.selector.raw_serial_str(),
            Some("07000001066eff57Dap-aB"),
            "must preserve exact USB descriptor mixed case over PnP uppercase"
        );
        assert_eq!(dap.associated_com_ports, vec!["COM7"]);
        assert!(dap.interfaces.contains(&ProbeUsbInterfaceKind::HidV1));
        assert!(
            dap.interfaces
                .contains(&ProbeUsbInterfaceKind::WinUsbBulkV2)
        );
        assert!(dap.interfaces.contains(&ProbeUsbInterfaceKind::CdcSerial));
        assert!(dap.interfaces.contains(&ProbeUsbInterfaceKind::MassStorage));

        // Multi-probe workspace resolution: requires user choice until local.toml remembers one
        let inv = ProbeInventory::from_connected(deduped, Vec::new());
        assert!(matches!(
            inv.resolve_workspace_probe(None, None, &BTreeMap::new()),
            ProbeResolution::NeedsUserChoice(ref choices) if choices.len() == 2
        ));
        // Even an uppercased serial in local.toml resolves to the probe's true mixed-case raw_serial!
        let local_upper = ProbeSelector::with_serial(ProbeKind::CmsisDap, "07000001066EFF57DAP-AB");
        match inv.resolve_workspace_probe(None, Some(&local_upper), &BTreeMap::new()) {
            ProbeResolution::Selected(chosen) => {
                assert_eq!(
                    chosen.selector.raw_serial_str(),
                    Some("07000001066eff57Dap-aB")
                );
            }
            other => panic!("expected Selected, got {other:?}"),
        }
    }

    #[test]
    fn parses_pnp_instance_ids_and_com_friendly_names() {
        assert_eq!(
            parse_pnp_usb_instance_id(r"USB\VID_0483&PID_3748\6&18E6232A&3&1"),
            Some((0x0483, 0x3748, None))
        );
        assert_eq!(
            parse_pnp_usb_instance_id(r"USB\VID_0D28&PID_0204\07000001066EFF57"),
            Some((0x0d28, 0x0204, Some("07000001066EFF57".into())))
        );
        assert_eq!(
            extract_com_port_from_friendly_name("STLink Virtual COM Port (COM14)"),
            Some("COM14".into())
        );
    }

    #[test]
    fn preserves_distinct_topologies_for_same_or_case_differing_serials_and_keeps_unreadable_warnings()
     {
        // 1. Two physical USB probes on different USB ports with the EXACT same clone serial
        //    must NOT merge into 1 probe and must resolve to `AmbiguousDuplicateSerial`.
        let clone_a = RawUsbProbeCandidate {
            probe_kind: ProbeKind::StLink,
            vendor_id: 0x0483,
            product_id: 0x3748,
            serial: Some("55FF6F0649805553".into()),
            serial_from_usb_descriptor: true,
            usb_confirmed_no_serial: false,
            product_name: Some("STM32 STLink".into()),
            container_id: None,
            usb_topology_key: Some("bus1:2.1".into()),
            interfaces: vec![ProbeUsbInterfaceKind::VendorStLink],
            associated_com_ports: Vec::new(),
        };
        let clone_b = RawUsbProbeCandidate {
            usb_topology_key: Some("bus1:2.2".into()),
            ..clone_a.clone()
        };
        let dedup_clones = deduplicate_usb_probe_candidates(vec![clone_a, clone_b]);
        assert_eq!(
            dedup_clones.len(),
            2,
            "distinct USB topologies with identical serial must remain 2 physical devices"
        );
        let inv_clones = ProbeInventory::from_connected(dedup_clones, Vec::new());
        assert_eq!(
            inv_clones.resolve_workspace_probe(None, None, &BTreeMap::new()),
            ProbeResolution::AmbiguousDuplicateSerial
        );
        assert!(
            inv_clones
                .validate_unique_addressing(
                    &ProbeSelector::with_serial(ProbeKind::StLink, "55FF6F0649805553"),
                    DeviceBackendKind::OpenOcd,
                    false,
                )
                .is_err()
        );

        // 2. Two CMSIS-DAP probes differing ONLY in serial case on different topologies must both
        //    keep their exact raw_serial deterministically regardless of enumeration order.
        let lower_dap = RawUsbProbeCandidate {
            probe_kind: ProbeKind::CmsisDap,
            vendor_id: 0x0d28,
            product_id: 0x0204,
            serial: Some("dap-case-01".into()),
            serial_from_usb_descriptor: true,
            usb_confirmed_no_serial: false,
            product_name: Some("CMSIS-DAP".into()),
            container_id: None,
            usb_topology_key: Some("bus1:4.1".into()),
            interfaces: vec![ProbeUsbInterfaceKind::WinUsbBulkV2],
            associated_com_ports: Vec::new(),
        };
        let upper_dap = RawUsbProbeCandidate {
            serial: Some("DAP-CASE-01".into()),
            usb_topology_key: Some("bus1:4.2".into()),
            ..lower_dap.clone()
        };
        let order_ab = deduplicate_usb_probe_candidates(vec![lower_dap.clone(), upper_dap.clone()]);
        let order_ba = deduplicate_usb_probe_candidates(vec![upper_dap, lower_dap]);
        assert_eq!(order_ab.len(), 2);
        assert_eq!(
            order_ab, order_ba,
            "dedup output must not depend on enumeration order"
        );
        assert_eq!(order_ab[0].selector.raw_serial_str(), Some("DAP-CASE-01"));
        assert_eq!(order_ab[1].selector.raw_serial_str(), Some("dap-case-01"));

        // 3. Two same-VID/PID ST-LINKs where Probe 1 has PnP+USB serial and Probe 2 fails USB open:
        //    warning for Probe 2 MUST NOT be suppressed by Probe 1's VID/PID PnP record, and
        //    single-probe auto-selection MUST be blocked!
        let pnp_probe1 = RawUsbProbeCandidate {
            probe_kind: ProbeKind::StLink,
            vendor_id: 0x0483,
            product_id: 0x374b,
            serial: Some("066EFF555056806687043519".into()),
            serial_from_usb_descriptor: false,
            usb_confirmed_no_serial: false,
            product_name: Some("STM32 STLink".into()),
            container_id: Some("{11111111-2222-3333-4444-555555555555}".into()),
            usb_topology_key: None,
            interfaces: vec![ProbeUsbInterfaceKind::VendorStLink],
            associated_com_ports: vec!["COM5".into()],
        };
        let rusb_probe1 = RawUsbProbeCandidate {
            probe_kind: ProbeKind::StLink,
            vendor_id: 0x0483,
            product_id: 0x374b,
            serial: Some("066EFF555056806687043519".into()),
            serial_from_usb_descriptor: true,
            usb_confirmed_no_serial: false,
            product_name: Some("STM32 STLink".into()),
            container_id: None,
            usb_topology_key: Some("bus1:1.1".into()),
            interfaces: vec![ProbeUsbInterfaceKind::VendorStLink],
            associated_com_ports: Vec::new(),
        };
        let inv_partial = reconcile_usb_discovery(
            vec![pnp_probe1],
            vec![
                RusbProbeObservation::Identified(rusb_probe1),
                RusbProbeObservation::Unreadable {
                    probe_kind: ProbeKind::StLink,
                    vendor_id: 0x0483,
                    product_id: 0x374b,
                    usb_topology_key: Some("bus1:1.2".into()),
                    error: "Access denied (insufficient permissions)".into(),
                },
            ],
        );
        assert!(
            inv_partial.has_unavailable(ProbeKind::StLink),
            "second same-VID/PID unreadable ST-LINK warning must not be suppressed"
        );
        assert!(
            matches!(
                inv_partial.resolve_workspace_probe(None, None, &BTreeMap::new()),
                ProbeResolution::NeedsUserChoice(_)
            ),
            "unreadable second probe must prevent silent single-probe auto-selection"
        );

        // 4. Global `app_serials` is strictly a preselection hint and NEVER auto-selects across workspaces.
        let probe_first = ConnectedProbe {
            selector: ProbeSelector::with_serial(ProbeKind::StLink, "STLINK-WS-B"),
            vendor_id: 0x0483,
            product_id: 0x3748,
            product_name: None,
            container_id: None,
            usb_topology_key: Some("bus1:1".into()),
            interfaces: Vec::new(),
            associated_com_ports: Vec::new(),
        };
        let probe_second = ConnectedProbe {
            selector: ProbeSelector::with_serial(ProbeKind::StLink, "STLINK-WS-A"),
            usb_topology_key: Some("bus1:2".into()),
            ..probe_first.clone()
        };
        let inv_two_stlinks =
            ProbeInventory::from_connected(vec![probe_first, probe_second], Vec::new());
        let mut global_serials = BTreeMap::new();
        global_serials.insert(ProbeKind::StLink, "STLINK-WS-A".to_string());
        match inv_two_stlinks.resolve_workspace_probe(None, None, &global_serials) {
            ProbeResolution::NeedsUserChoice(choices) => {
                assert_eq!(choices.len(), 2);
                assert_eq!(
                    ProbeInventory::preselected_choice_index(&choices, &global_serials),
                    1,
                    "global serial must preselect index 1 without skipping confirmation"
                );
            }
            other => {
                panic!("expected NeedsUserChoice even when global serial exists, got {other:?}")
            }
        }
    }
}
