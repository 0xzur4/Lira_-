//! `nftables` Dual Profile & Kernel-Enforced SecLab Scope Guard
//! (`LiraiOS-Plan.md` Section 0 #7, Section 4.5, Step 2).
//!
//! Generates and applies the exact Section 4.5 `nftables` rulesets:
//! - Profile 1 (`table inet lirai_shield`): Daily Shield default input drop policy.
//! - Profile 2 (`table inet lirai_seclab_scope`): Dynamic `set authorized_targets`
//!   populated from `seclab_scope.json` + kernel egress drop for cgroup `0x00100001`:
//!   `meta cgroup == 0x00100001 ip daddr != @authorized_targets log prefix "SECLAB_SCOPE_DROP: " drop`

use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::{Arc, Mutex};

use lirai_proto::{SecLabMode, SecLabScope};
use thiserror::Error;

/// Exact log prefix mandated by Section 4.5 for out-of-scope SecLab egress drops.
pub const SECLAB_SCOPE_DROP_PREFIX: &str = "SECLAB_SCOPE_DROP: ";

/// Default SecLab container cgroup identifier from Section 4.5.
pub const DEFAULT_SECLAB_CGROUP_ID: &str = "0x00100001";

/// Errors produced during CIDR parsing, ruleset validation, or `nftables` application.
#[derive(Debug, Error)]
pub enum FirewallError {
    #[error("Invalid IPv4 CIDR '{cidr}': {reason}")]
    InvalidCidr { cidr: String, reason: String },

    #[error("Invalid cgroup identifier '{0}' (expected 0x-prefixed 32-bit hex)")]
    InvalidCgroupId(String),

    #[error("Failed to load seclab_scope.json from '{path}': {reason}")]
    ScopeLoadFailed { path: String, reason: String },

    #[error("nftables command failed: {0}")]
    NftApplyFailed(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Parsed IPv4 CIDR block used both for strict `nftables` validation and exact kernel-mirroring
/// packet evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ipv4Cidr {
    network: u32,
    mask: u32,
    prefix_len: u8,
}

impl Ipv4Cidr {
    /// Parses an IPv4 CIDR (e.g. `"10.10.0.0/16"`, `"127.0.0.0/8"`, or bare `"10.10.1.5"` -> `/32`).
    pub fn parse(raw: &str) -> Result<Self, FirewallError> {
        let trimmed = raw.trim();
        let (ip_str, prefix_len) = match trimmed.split_once('/') {
            Some((ip, bits)) => {
                let len: u8 = bits.parse().map_err(|_| FirewallError::InvalidCidr {
                    cidr: trimmed.to_string(),
                    reason: "invalid prefix length".to_string(),
                })?;
                if len > 32 {
                    return Err(FirewallError::InvalidCidr {
                        cidr: trimmed.to_string(),
                        reason: "IPv4 prefix length must be <= 32".to_string(),
                    });
                }
                (ip, len)
            }
            None => (trimmed, 32),
        };

        let addr: Ipv4Addr = ip_str.parse().map_err(|_| FirewallError::InvalidCidr {
            cidr: trimmed.to_string(),
            reason: "invalid IPv4 address".to_string(),
        })?;

        let mask = if prefix_len == 0 {
            0u32
        } else {
            !0u32 << (32 - u32::from(prefix_len))
        };
        let network = u32::from(addr) & mask;

        Ok(Self {
            network,
            mask,
            prefix_len,
        })
    }

    /// Returns `true` if `ip` lies inside this CIDR range.
    #[must_use]
    pub fn contains(self, ip: Ipv4Addr) -> bool {
        (u32::from(ip) & self.mask) == self.network
    }

    /// Canonical normalized CIDR formatting (e.g. `"10.10.0.0/16"`).
    #[must_use]
    pub fn to_canonical_string(self) -> String {
        format!("{}/{}", Ipv4Addr::from(self.network), self.prefix_len)
    }
}

/// Parses a hex cgroup identifier such as `"0x00100001"` into a validated `u32`.
pub fn parse_cgroup_id(raw: &str) -> Result<u32, FirewallError> {
    let trimmed = raw.trim();
    let hex_part = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .ok_or_else(|| FirewallError::InvalidCgroupId(trimmed.to_string()))?;
    if hex_part.is_empty() || hex_part.len() > 8 {
        return Err(FirewallError::InvalidCgroupId(trimmed.to_string()));
    }
    u32::from_str_radix(hex_part, 16)
        .map_err(|_| FirewallError::InvalidCgroupId(trimmed.to_string()))
}

/// Validates and compiles a [`SecLabScope`] into parsed CIDR matchers and numeric cgroup ID.
#[derive(Debug, Clone)]
pub struct CompiledSecLabScope {
    pub raw: SecLabScope,
    pub cgroup_id_u32: u32,
    pub cidrs: Vec<Ipv4Cidr>,
}

impl CompiledSecLabScope {
    pub fn compile(scope: &SecLabScope) -> Result<Self, FirewallError> {
        let cgroup_id_u32 = parse_cgroup_id(&scope.cgroup_id)?;
        let mut cidrs = Vec::with_capacity(scope.authorized_cidrs.len());
        for raw_cidr in &scope.authorized_cidrs {
            cidrs.push(Ipv4Cidr::parse(raw_cidr)?);
        }
        Ok(Self {
            raw: scope.clone(),
            cgroup_id_u32,
            cidrs,
        })
    }

    /// Returns `true` if `dst_ip` is permitted by `@authorized_targets`.
    #[must_use]
    pub fn is_authorized_ip(&self, dst_ip: Ipv4Addr) -> bool {
        self.cidrs.iter().any(|c| c.contains(dst_ip))
    }
}

/// Simulated/evaluated outbound packet metadata for kernel-mirroring Scope Guard checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EgressPacket {
    pub cgroup_id: u32,
    pub dst_ip: Ipv4Addr,
    pub dst_port: u16,
}

/// Simulated/evaluated inbound packet metadata for Daily Shield checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngressPacket {
    pub in_interface: String,
    pub established_or_related: bool,
    pub is_icmpv6_nd: bool,
}

/// Packet evaluation verdict mirroring `nftables` kernel behavior.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PacketVerdict {
    Accept,
    Drop {
        log_prefix: Option<&'static str>,
        reason: String,
    },
}

impl PacketVerdict {
    #[must_use]
    pub const fn is_accepted(&self) -> bool {
        matches!(self, Self::Accept)
    }

    #[must_use]
    pub const fn is_dropped(&self) -> bool {
        matches!(self, Self::Drop { .. })
    }
}

/// Renders the exact Section 4.5 Profile 1 Daily Shield `nftables` ruleset (`table inet lirai_shield`).
#[must_use]
pub fn render_daily_shield_nft() -> String {
    [
        "table inet lirai_shield {",
        "    chain input {",
        "        type filter hook input priority 0; policy drop;",
        "        iifname \"lo\" accept",
        "        ct state established,related accept",
        "        icmpv6 type { nd-neighbor-solicit, nd-neighbor-advert, nd-router-advert } accept",
        "    }",
        "    chain output {",
        "        type filter hook output priority 0; policy accept;",
        "    }",
        "}",
    ]
    .join("\n")
}

/// Renders the exact Section 4.5 Profile 2 SecLab Scope Enforcement `nftables` ruleset
/// (`table inet lirai_seclab_scope`) populated dynamically from `scope`.
pub fn render_seclab_scope_nft(scope: &SecLabScope) -> Result<String, FirewallError> {
    let compiled = CompiledSecLabScope::compile(scope)?;
    let cgroup_hex = format!("0x{:08x}", compiled.cgroup_id_u32);

    let mut lines = vec![
        "table inet lirai_seclab_scope {".to_string(),
        "    set authorized_targets {".to_string(),
        "        type ipv4_addr; flags interval;".to_string(),
    ];

    if !compiled.cidrs.is_empty() {
        let elements = compiled
            .cidrs
            .iter()
            .map(|c| c.to_canonical_string())
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("        elements = {{ {elements} }}"));
    }

    lines.push("    }".to_string());
    lines.push("    chain seclab_egress {".to_string());
    lines.push("        type filter hook output priority -10; policy accept;".to_string());
    lines.push(format!(
        "        meta cgroup == {cgroup_hex} ip daddr != @authorized_targets log prefix \"{SECLAB_SCOPE_DROP_PREFIX}\" drop"
    ));
    lines.push("    }".to_string());
    lines.push("}".to_string());

    Ok(lines.join("\n"))
}

/// Loads and validates a `seclab_scope.json` configuration file from disk.
pub fn load_seclab_scope(path: &Path) -> Result<SecLabScope, FirewallError> {
    let content = std::fs::read_to_string(path).map_err(|e| FirewallError::ScopeLoadFailed {
        path: path.display().to_string(),
        reason: e.to_string(),
    })?;
    let scope: SecLabScope =
        serde_json::from_str(&content).map_err(|e| FirewallError::ScopeLoadFailed {
            path: path.display().to_string(),
            reason: e.to_string(),
        })?;
    CompiledSecLabScope::compile(&scope)?;
    Ok(scope)
}

/// Pluggable backend for applying `nftables` rulesets on Linux or simulating them in tests.
pub trait FirewallBackend: Send + Sync {
    /// Applies the Daily Shield (`table inet lirai_shield`) ruleset.
    fn apply_daily_shield(&self, ruleset: &str) -> Result<usize, FirewallError>;

    /// Applies the SecLab Scope Guard (`table inet lirai_seclab_scope`) ruleset.
    fn apply_seclab_scope(&self, ruleset: &str) -> Result<usize, FirewallError>;

    /// Removes `table inet lirai_seclab_scope` when switching back to `Daily` mode.
    fn remove_seclab_scope(&self) -> Result<(), FirewallError>;
}

/// Authentic Linux `nftables` backend invoking `/usr/bin/nft -f -` over stdin without shell expansion.
#[derive(Debug, Default, Clone)]
pub struct LinuxNftablesBackend;

impl LinuxNftablesBackend {
    #[cfg(target_os = "linux")]
    fn run_nft_stdin(script: &str) -> Result<(), FirewallError> {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let mut child = Command::new("nft")
            .args(["-f", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(script.as_bytes())?;
        }
        let output = child.wait_with_output()?;
        if !output.status.success() {
            return Err(FirewallError::NftApplyFailed(
                String::from_utf8_lossy(&output.stderr).trim().to_string(),
            ));
        }
        Ok(())
    }
}

impl FirewallBackend for LinuxNftablesBackend {
    fn apply_daily_shield(&self, ruleset: &str) -> Result<usize, FirewallError> {
        #[cfg(target_os = "linux")]
        {
            // Flush prior table cleanly before loading new atomic ruleset.
            let atomic = format!(
                "table inet lirai_shield\nflush table inet lirai_shield\n{ruleset}\n"
            );
            Self::run_nft_stdin(&atomic)?;
            Ok(5)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = ruleset;
            Err(FirewallError::NftApplyFailed(
                "LinuxNftablesBackend requires a Linux host with nftables".to_string(),
            ))
        }
    }

    fn apply_seclab_scope(&self, ruleset: &str) -> Result<usize, FirewallError> {
        #[cfg(target_os = "linux")]
        {
            let atomic = format!(
                "table inet lirai_seclab_scope\nflush table inet lirai_seclab_scope\n{ruleset}\n"
            );
            Self::run_nft_stdin(&atomic)?;
            Ok(2)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = ruleset;
            Err(FirewallError::NftApplyFailed(
                "LinuxNftablesBackend requires a Linux host with nftables".to_string(),
            ))
        }
    }

    fn remove_seclab_scope(&self) -> Result<(), FirewallError> {
        #[cfg(target_os = "linux")]
        {
            let _ = std::process::Command::new("nft")
                .args(["delete", "table", "inet", "lirai_seclab_scope"])
                .output();
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            Ok(())
        }
    }
}

/// In-memory `nftables` backend storing rendered rulesets for cross-platform verification and testing.
#[derive(Debug, Default)]
pub struct InMemoryFirewallBackend {
    shield_ruleset: Mutex<Option<String>>,
    seclab_ruleset: Mutex<Option<String>>,
}

impl InMemoryFirewallBackend {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn current_shield_ruleset(&self) -> Option<String> {
        self.shield_ruleset
            .lock()
            .expect("shield mutex poisoned")
            .clone()
    }

    #[must_use]
    pub fn current_seclab_ruleset(&self) -> Option<String> {
        self.seclab_ruleset
            .lock()
            .expect("seclab mutex poisoned")
            .clone()
    }
}

impl FirewallBackend for InMemoryFirewallBackend {
    fn apply_daily_shield(&self, ruleset: &str) -> Result<usize, FirewallError> {
        *self.shield_ruleset.lock().expect("shield mutex poisoned") = Some(ruleset.to_string());
        Ok(5)
    }

    fn apply_seclab_scope(&self, ruleset: &str) -> Result<usize, FirewallError> {
        *self.seclab_ruleset.lock().expect("seclab mutex poisoned") = Some(ruleset.to_string());
        Ok(2)
    }

    fn remove_seclab_scope(&self) -> Result<(), FirewallError> {
        *self.seclab_ruleset.lock().expect("seclab mutex poisoned") = None;
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct FirewallState {
    mode: SecLabMode,
    compiled_scope: CompiledSecLabScope,
    active_rules: usize,
    last_shield_nft: String,
    last_seclab_nft: Option<String>,
}

/// Dual-profile `nftables` manager & kernel-mirroring packet evaluator.
pub struct FirewallManager {
    backend: Arc<dyn FirewallBackend>,
    state: Mutex<FirewallState>,
}

impl std::fmt::Debug for FirewallManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let st = self.state.lock().map(|s| (s.mode, s.active_rules)).ok();
        f.debug_struct("FirewallManager")
            .field("state", &st)
            .finish_non_exhaustive()
    }
}

impl FirewallManager {
    /// Initializes the firewall with Profile 1 (`Daily Shield`) active by default.
    pub fn new(backend: Arc<dyn FirewallBackend>) -> Result<Self, FirewallError> {
        let default_scope = SecLabScope::default();
        let compiled_scope = CompiledSecLabScope::compile(&default_scope)?;
        let shield_nft = render_daily_shield_nft();
        let shield_rules = backend.apply_daily_shield(&shield_nft)?;

        Ok(Self {
            backend,
            state: Mutex::new(FirewallState {
                mode: SecLabMode::Daily,
                compiled_scope,
                active_rules: shield_rules,
                last_shield_nft: shield_nft,
                last_seclab_nft: None,
            }),
        })
    }

    /// Applies the requested [`SecLabMode`] and optional [`SecLabScope`] into `nftables`.
    pub fn apply_profile(
        &self,
        mode: SecLabMode,
        scope: Option<SecLabScope>,
    ) -> Result<usize, FirewallError> {
        let mut st = self.state.lock().expect("firewall state mutex poisoned");

        let shield_nft = render_daily_shield_nft();
        let shield_rules = self.backend.apply_daily_shield(&shield_nft)?;
        st.last_shield_nft = shield_nft;

        match mode {
            SecLabMode::Daily => {
                self.backend.remove_seclab_scope()?;
                if let Some(s) = scope {
                    st.compiled_scope = CompiledSecLabScope::compile(&s)?;
                }
                st.mode = SecLabMode::Daily;
                st.last_seclab_nft = None;
                st.active_rules = shield_rules;
                Ok(st.active_rules)
            }
            SecLabMode::SecLabStandard | SecLabMode::SecLabNetAudit => {
                let effective_scope = scope.unwrap_or_else(|| st.compiled_scope.raw.clone());
                let compiled = CompiledSecLabScope::compile(&effective_scope)?;
                let seclab_nft = render_seclab_scope_nft(&effective_scope)?;
                let seclab_rules = self.backend.apply_seclab_scope(&seclab_nft)?;
                st.mode = mode;
                st.compiled_scope = compiled;
                st.last_seclab_nft = Some(seclab_nft);
                st.active_rules = shield_rules + seclab_rules;
                Ok(st.active_rules)
            }
        }
    }

    /// Evaluates an outbound IPv4 packet against the active kernel `lirai_seclab_scope` rule.
    #[must_use]
    pub fn evaluate_egress(&self, pkt: EgressPacket) -> PacketVerdict {
        let st = self.state.lock().expect("firewall state mutex poisoned");
        if st.mode == SecLabMode::Daily {
            return PacketVerdict::Accept;
        }
        if pkt.cgroup_id == st.compiled_scope.cgroup_id_u32
            && !st.compiled_scope.is_authorized_ip(pkt.dst_ip)
        {
            return PacketVerdict::Drop {
                log_prefix: Some(SECLAB_SCOPE_DROP_PREFIX),
                reason: format!(
                    "SecLab cgroup 0x{:08x} packet to {}:{} outside authorized_targets {:?}",
                    pkt.cgroup_id, pkt.dst_ip, pkt.dst_port, st.compiled_scope.raw.authorized_cidrs
                ),
            };
        }
        PacketVerdict::Accept
    }

    /// Evaluates an inbound packet against Profile 1 (`table inet lirai_shield`, default drop).
    #[must_use]
    pub fn evaluate_ingress(&self, pkt: &IngressPacket) -> PacketVerdict {
        if pkt.in_interface == "lo" || pkt.established_or_related || pkt.is_icmpv6_nd {
            PacketVerdict::Accept
        } else {
            PacketVerdict::Drop {
                log_prefix: None,
                reason: format!(
                    "Daily Shield default input drop policy rejected unsolicited inbound packet on '{}'",
                    pkt.in_interface
                ),
            }
        }
    }

    #[must_use]
    pub fn current_mode(&self) -> SecLabMode {
        self.state.lock().expect("firewall mutex").mode
    }

    #[must_use]
    pub fn current_scope(&self) -> SecLabScope {
        self.state
            .lock()
            .expect("firewall mutex")
            .compiled_scope
            .raw
            .clone()
    }

    #[must_use]
    pub fn active_rule_count(&self) -> usize {
        self.state.lock().expect("firewall mutex").active_rules
    }

    #[must_use]
    pub fn last_shield_ruleset(&self) -> String {
        self.state
            .lock()
            .expect("firewall mutex")
            .last_shield_nft
            .clone()
    }

    #[must_use]
    pub fn last_seclab_ruleset(&self) -> Option<String> {
        self.state
            .lock()
            .expect("firewall mutex")
            .last_seclab_nft
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_nftables_rulesets_match_section_4_5_exactly() {
        let shield = render_daily_shield_nft();
        assert!(shield.contains("table inet lirai_shield {"));
        assert!(shield.contains("type filter hook input priority 0; policy drop;"));
        assert!(shield.contains("iifname \"lo\" accept"));
        assert!(shield.contains("ct state established,related accept"));
        assert!(shield.contains(
            "icmpv6 type { nd-neighbor-solicit, nd-neighbor-advert, nd-router-advert } accept"
        ));
        assert!(shield.contains("type filter hook output priority 0; policy accept;"));

        let scope = SecLabScope::default();
        let seclab = render_seclab_scope_nft(&scope).expect("render seclab");
        assert!(seclab.contains("table inet lirai_seclab_scope {"));
        assert!(seclab.contains("set authorized_targets {"));
        assert!(seclab.contains("type ipv4_addr; flags interval;"));
        assert!(seclab.contains("elements = { 127.0.0.0/8, 10.10.0.0/16 }"));
        assert!(seclab.contains("chain seclab_egress {"));
        assert!(seclab.contains("type filter hook output priority -10; policy accept;"));
        assert!(seclab.contains(
            "meta cgroup == 0x00100001 ip daddr != @authorized_targets log prefix \"SECLAB_SCOPE_DROP: \" drop"
        ));
    }

    #[test]
    fn seclab_scope_drops_out_of_scope_ips_and_allows_authorized_cidrs() {
        let backend = Arc::new(InMemoryFirewallBackend::new());
        let fw = FirewallManager::new(backend.clone()).expect("init firewall");

        // Daily Shield drops unsolicited inbound packets on eth0, allows loopback & established.
        assert!(fw
            .evaluate_ingress(&IngressPacket {
                in_interface: "eth0".into(),
                established_or_related: false,
                is_icmpv6_nd: false,
            })
            .is_dropped());
        assert!(fw
            .evaluate_ingress(&IngressPacket {
                in_interface: "lo".into(),
                established_or_related: false,
                is_icmpv6_nd: false,
            })
            .is_accepted());

        // Switch to SecLabStandard with custom seclab_scope.json targets.
        let scope = SecLabScope {
            authorized_cidrs: vec!["127.0.0.0/8".into(), "10.10.0.0/16".into()],
            authorized_domains: vec!["lab.internal".into()],
            cgroup_id: "0x00100001".into(),
        };
        fw.apply_profile(SecLabMode::SecLabStandard, Some(scope))
            .expect("apply seclab scope");
        assert!(backend.current_seclab_ruleset().is_some());

        // Authorized targets inside 10.10.0.0/16 and 127.0.0.0/8 are ACCEPTED.
        assert!(fw
            .evaluate_egress(EgressPacket {
                cgroup_id: 0x0010_0001,
                dst_ip: Ipv4Addr::new(10, 10, 42, 7),
                dst_port: 80,
            })
            .is_accepted());
        assert!(fw
            .evaluate_egress(EgressPacket {
                cgroup_id: 0x0010_0001,
                dst_ip: Ipv4Addr::new(127, 0, 0, 1),
                dst_port: 8080,
            })
            .is_accepted());

        // Unauthorized external IP (e.g. 8.8.8.8 or 192.168.1.1) from SecLab cgroup is DROPPED!
        let dropped = fw.evaluate_egress(EgressPacket {
            cgroup_id: 0x0010_0001,
            dst_ip: Ipv4Addr::new(8, 8, 8, 8),
            dst_port: 53,
        });
        assert!(matches!(
            dropped,
            PacketVerdict::Drop {
                log_prefix: Some(SECLAB_SCOPE_DROP_PREFIX),
                ..
            }
        ));

        // Non-SecLab host cgroup packets remain unaffected.
        assert!(fw
            .evaluate_egress(EgressPacket {
                cgroup_id: 0x0000_0000,
                dst_ip: Ipv4Addr::new(8, 8, 8, 8),
                dst_port: 53,
            })
            .is_accepted());
    }

    #[test]
    fn rejects_nftables_injection_in_cidr_or_cgroup() {
        let bad_scope = SecLabScope {
            authorized_cidrs: vec!["10.10.0.0/16 }; accept; #".into()],
            authorized_domains: vec![],
            cgroup_id: "0x00100001".into(),
        };
        assert!(matches!(
            render_seclab_scope_nft(&bad_scope),
            Err(FirewallError::InvalidCidr { .. })
        ));

        let bad_cgroup = SecLabScope {
            authorized_cidrs: vec!["10.10.0.0/16".into()],
            authorized_domains: vec![],
            cgroup_id: "0x00100001 accept".into(),
        };
        assert!(matches!(
            render_seclab_scope_nft(&bad_cgroup),
            Err(FirewallError::InvalidCgroupId(_))
        ));
    }

    #[test]
    fn loads_seclab_scope_json_and_populates_authorized_targets() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let scope_path = dir.path().join("seclab_scope.json");
        std::fs::write(
            &scope_path,
            r#"{
                "authorized_cidrs": ["127.0.0.0/8", "10.10.0.0/16", "172.16.42.0/24"],
                "authorized_domains": ["lab.local"],
                "cgroup_id": "0x00100001"
            }"#,
        )
        .expect("write scope json");

        let scope = load_seclab_scope(&scope_path).expect("load scope json");
        let rendered = render_seclab_scope_nft(&scope).expect("render loaded scope");
        assert!(rendered.contains("elements = { 127.0.0.0/8, 10.10.0.0/16, 172.16.42.0/24 }"));
    }
}
