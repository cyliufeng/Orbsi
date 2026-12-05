use base64::Engine as _;
use serde_yaml_ng::{Mapping, Value};
use std::collections::HashSet;
use url::Url;

use crate::config::{NodeItem, ProxyMode};

#[derive(Debug, Clone)]
pub struct ParsedProfile {
    pub normalized_yaml: String,
    pub nodes: Vec<NodeItem>,
    pub primary_group: String,
}

#[derive(Debug, Clone)]
pub struct RuntimeConfigOptions {
    pub controller_addr: String,
    pub controller_secret: String,
    pub mode: ProxyMode,
    pub override_dns: bool,
    pub ipv6: bool,
    pub tun_enable: bool,
    pub selected_node: Option<String>,
    /// Optional global rules YAML (`rule-providers` + `rules`) that overrides the subscription's
    /// bundled rules when `tun_enable == true`. Target `PROXY` is rewritten to `primary_group`.
    pub global_rules_yaml: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RuntimeConfigResult {
    pub yaml: String,
    pub primary_group: String,
    pub nodes: Vec<NodeItem>,
}

/// Parses a Clash/Mihomo YAML config, a plain URI list, or a Base64-encoded subscription
/// into a normalized Clash/Mihomo YAML and extracts all real proxy nodes.
pub fn parse_subscription_content(raw: &str) -> Result<ParsedProfile, String> {
    let trimmed = raw.trim().trim_start_matches('\u{feff}');
    if trimmed.is_empty() {
        return Err("订阅内容为空，请检查链接或 YAML 文件".to_string());
    }

    // 1. Try parsing directly as Clash/Mihomo YAML
    if let Ok(Value::Mapping(mut map)) = serde_yaml_ng::from_str::<Value>(trimmed) {
        if map.contains_key(Value::String("proxies".into()))
            || map.contains_key(Value::String("proxy-providers".into()))
        {
            return finalize_yaml_mapping(&mut map);
        }
    }

    // 2. Try plain URI lines or Base64-decoded URI lines
    let decoded_text = if looks_like_proxy_uri_list(trimmed) {
        trimmed.to_string()
    } else if let Some(decoded) = try_decode_base64_text(trimmed) {
        // Sometimes subscriptions base64-encode a full YAML!
        if let Ok(Value::Mapping(mut map)) = serde_yaml_ng::from_str::<Value>(&decoded) {
            if map.contains_key(Value::String("proxies".into())) {
                return finalize_yaml_mapping(&mut map);
            }
        }
        decoded
    } else {
        return Err("无法识别该配置格式：请提供标准 Clash / Mihomo YAML 或通用订阅链接".to_string());
    };

    let proxies = parse_uri_lines(&decoded_text);
    if proxies.is_empty() {
        return Err("未在订阅内容中解析出可用节点（支持 YAML、VLESS/VMess/Trojan/SS/Hysteria2）".to_string());
    }

    let mut root = Mapping::new();
    root.insert(
        Value::String("proxies".into()),
        Value::Sequence(proxies),
    );
    finalize_yaml_mapping(&mut root)
}

fn finalize_yaml_mapping(map: &mut Mapping) -> Result<ParsedProfile, String> {
    let nodes = extract_nodes_from_mapping(map);
    if nodes.is_empty() {
        return Err("配置文件中没有找到任何可用节点（proxies 为空）".to_string());
    }

    let primary_group = detect_or_inject_primary_group(map, &nodes);
    ensure_rules_exist(map, &primary_group);

    let normalized_yaml = serde_yaml_ng::to_string(&Value::Mapping(map.clone()))
        .map_err(|e| format!("生成规范 YAML 失败: {e}"))?;

    Ok(ParsedProfile {
        normalized_yaml,
        nodes,
        primary_group,
    })
}

/// Builds the exact runtime YAML passed to Mihomo v1.19.34.
/// Strictly enforces:
/// - Pure TUN mode (mixed-port/port/socks-port disabled, zero system proxy)
/// - Zero background auto-switch (`url-test` / `fallback` / `load-balance` neutralized into passive
///   `select` delegates to `primary_group` so active connections never drop mid-session)
/// - Anti-freeze Windows TUN defaults (`stack: system`, `mtu: 1500`, `find-process-mode: off` unless
///   rules reference `PROCESS-*`, TCP keep-alive 15s, `geodata-loader: memconservative`)
/// - Zero Fake-IP `NXDOMAIN` flakes (`enhanced-mode: redir-host` + `respect-rules: true` + `sniffer`
///   + `profile.store-selected/store-fake-ip: false`, while preserving imported YAML `dns:` when
///   `override_dns == false` and explicitly supplied)
/// - Fast disconnected speed-test probe (`!tun_enable` strips `rule-providers` so probing starts in <1s)
/// - IPv6 OFF by default (enforces `ipv6: false` unless enabled)
pub fn build_runtime_config(
    raw_yaml: &str,
    opts: &RuntimeConfigOptions,
) -> Result<RuntimeConfigResult, String> {
    let parsed = parse_subscription_content(raw_yaml)?;
    let mut map = match serde_yaml_ng::from_str::<Value>(&parsed.normalized_yaml)
        .map_err(|e| format!("解析规范 YAML 失败: {e}"))?
    {
        Value::Mapping(m) => m,
        _ => return Err("配置文件根节点必须是 YAML 映射".to_string()),
    };

    // Core controller & pure-TUN inbound hygiene (no system proxy ports needed)
    map.insert(
        Value::String("external-controller".into()),
        Value::String(opts.controller_addr.clone()),
    );
    map.insert(
        Value::String("secret".into()),
        Value::String(opts.controller_secret.clone()),
    );
    map.insert(Value::String("port".into()), Value::Number(0.into()));
    map.insert(Value::String("socks-port".into()), Value::Number(0.into()));
    map.insert(Value::String("mixed-port".into()), Value::Number(0.into()));
    map.insert(Value::String("redir-port".into()), Value::Number(0.into()));
    map.insert(Value::String("tproxy-port".into()), Value::Number(0.into()));
    map.insert(Value::String("allow-lan".into()), Value::Bool(false));
    map.insert(
        Value::String("mode".into()),
        Value::String(opts.mode.as_mihomo_str().into()),
    );
    map.insert(Value::String("ipv6".into()), Value::Bool(opts.ipv6));
    map.insert(Value::String("log-level".into()), Value::String("warning".into()));
    map.insert(Value::String("unified-delay".into()), Value::Bool(true));
    map.insert(Value::String("tcp-concurrent".into()), Value::Bool(true));
    map.insert(Value::String("keep-alive-idle".into()), Value::Number(15.into()));
    map.insert(
        Value::String("keep-alive-interval".into()),
        Value::Number(15.into()),
    );
    map.insert(Value::String("disable-keep-alive".into()), Value::Bool(false));
    map.insert(
        Value::String("geodata-loader".into()),
        Value::String("memconservative".into()),
    );
    map.insert(Value::String("geo-auto-update".into()), Value::Bool(false));

    // Disable persistent cache.db node/fake-ip state so Orbsi is always the single source of truth
    // and stale Fake-IP entries can never survive across reconnects.
    let mut profile_map = Mapping::new();
    profile_map.insert(Value::String("store-selected".into()), Value::Bool(false));
    profile_map.insert(Value::String("store-fake-ip".into()), Value::Bool(false));
    map.insert(Value::String("profile".into()), Value::Mapping(profile_map));

    // Neutralize background url-test / fallback / load-balance groups so Mihomo never wastes CPU/RAM
    // probing dozens of nodes in the background or silently switches nodes mid-connection.
    neutralize_auto_switch_groups(&mut map, &parsed.primary_group);

    // Put selected node first inside primary select group so Mihomo boots straight onto it
    if let Some(target_node) = opts.selected_node.as_deref() {
        promote_selected_node(&mut map, &parsed.primary_group, target_node);
    }

    if !opts.tun_enable {
        // Temporary disconnected speed-test probe: skip remote rule-provider downloads entirely so
        // probing starts in ~0.5s even when rule-providers live on raw.githubusercontent.com.
        map.remove(Value::String("rule-providers".into()));
        map.insert(
            Value::String("rules".into()),
            Value::Sequence(vec![Value::String("MATCH,DIRECT".into())]),
        );
        map.insert(
            Value::String("find-process-mode".into()),
            Value::String("off".into()),
        );
    } else {
        // When global rules are enabled, replace the subscription's rules & rule-providers with
        // Orbsi's global rules YAML (rewriting target `PROXY` -> `primary_group`) before hardening
        // rule-providers and checking for PROCESS-* rules.
        if let Some(ref global_yaml) = opts.global_rules_yaml {
            crate::global_rules::apply_global_rules_to_mapping(
                &mut map,
                global_yaml,
                &parsed.primary_group,
            )?;
        }

        // Route remote HTTP rule-providers through primary_group with local disk cache paths so
        // GitHub-hosted .mrs/.yaml rulesets download reliably in China and cache across restarts.
        harden_rule_providers(&mut map, &parsed.primary_group);

        // Only enable Windows socket-table process inspection if rules actually match PROCESS-*.
        let has_proc_rules = rules_use_process_matching(&map);
        map.insert(
            Value::String("find-process-mode".into()),
            Value::String(if has_proc_rules { "strict" } else { "off" }.into()),
        );

        // Always load TLS/HTTP/QUIC sniffer for TUN so domain rules match cleanly with redir-host.
        ensure_sniffer(&mut map);
    }

    // DNS policy:
    // - override_dns == true: inject Orbsi's encrypted DoH redir-host DNS (zero Fake-IP NXDOMAIN,
    //   domestic DoH for direct/CN + proxied TCP DNS for overseas).
    // - override_dns == false (DEFAULT): preserve imported YAML's upstream DNS choices (aligning
    //   `dns.ipv6`). TUN must own DNS handling for dns-hijack, so force it enabled and remove a
    //   subscription's local `listen` socket, which can collide with another core/process.
    //   When the YAML omits `dns:` entirely and TUN is enabled, inject Orbsi's stable defaults.
    if opts.override_dns {
        map.insert(
            Value::String("dns".into()),
            build_stable_redir_dns(opts.ipv6, true),
        );
    } else if let Some(Value::Mapping(dns_map)) = map.get_mut(Value::String("dns".into())) {
        dns_map.insert(Value::String("ipv6".into()), Value::Bool(opts.ipv6));
    } else if opts.tun_enable {
        map.insert(
            Value::String("dns".into()),
            build_stable_redir_dns(opts.ipv6, false),
        );
    }

    if opts.tun_enable {
        if let Some(Value::Mapping(dns_map)) = map.get_mut(Value::String("dns".into())) {
            // TUN hijacks system DNS packets directly. A local listener configured by a
            // subscription is unnecessary here and may fail to bind (for example, port 1053).
            dns_map.remove(Value::String("listen".into()));
            dns_map.insert(Value::String("enable".into()), Value::Bool(true));
        }
    }

    // Pure TUN Virtual NIC block (Mihomo v1.19.34 anti-freeze Windows defaults)
    map.insert(
        Value::String("tun".into()),
        build_tun_value(opts.tun_enable, opts.ipv6),
    );

    let yaml = serde_yaml_ng::to_string(&Value::Mapping(map))
        .map_err(|e| format!("序列化运行配置失败: {e}"))?;

    Ok(RuntimeConfigResult {
        yaml,
        primary_group: parsed.primary_group,
        nodes: parsed.nodes,
    })
}

fn build_tun_value(enable: bool, ipv6: bool) -> Value {
    let mut tun = Mapping::new();
    tun.insert(Value::String("enable".into()), Value::Bool(enable));
    tun.insert(Value::String("device".into()), Value::String("Orbsi".into()));
    // Native Windows `system` stack avoids gVisor userspace heap bloat and mixed-mode QUIC stalls.
    tun.insert(Value::String("stack".into()), Value::String("system".into()));
    // Standard 1500 MTU prevents jumbo-frame PMTU blackholes on Wi-Fi, PPPoE, and Hyper-V NICs.
    tun.insert(Value::String("mtu".into()), Value::Number(1500.into()));
    tun.insert(Value::String("auto-route".into()), Value::Bool(true));
    tun.insert(
        Value::String("auto-detect-interface".into()),
        Value::Bool(true),
    );
    tun.insert(Value::String("strict-route".into()), Value::Bool(false));
    tun.insert(
        Value::String("endpoint-independent-nat".into()),
        Value::Bool(true),
    );
    tun.insert(
        Value::String("dns-hijack".into()),
        Value::Sequence(vec![
            Value::String("any:53".into()),
            Value::String("tcp://any:53".into()),
        ]),
    );
    let mut excludes = vec![
        "127.0.0.0/8",
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "169.254.0.0/16",
        "224.0.0.0/4",
        // KDE Connect and similar LAN discovery protocols send limited broadcasts to
        // 255.255.255.255, which must stay on the physical LAN instead of entering TUN.
        "255.255.255.255/32",
    ];
    if ipv6 {
        excludes.extend(["fe80::/10", "fc00::/7"]);
    }
    tun.insert(
        Value::String("route-exclude-address".into()),
        Value::Sequence(excludes.into_iter().map(|s| Value::String(s.into())).collect()),
    );
    Value::Mapping(tun)
}

/// Builds a rock-solid `redir-host` DNS block with `respect-rules: true` and domestic resilience:
/// - Always returns real IP addresses (never synthetic 198.18.x.x Fake-IPs -> zero NXDOMAIN flakes).
/// - Domestic/CN domains & Windows NCSI resolve directly via fast CN DNS even if the active proxy
///   node is unreachable or remote `cn.mrs` rulesets haven't finished loading yet.
/// - Overseas domains resolve cleanly over `tcp://8.8.8.8` & `tcp://1.1.1.1` inside the encrypted
///   proxy tunnel (zero GFW poisoning, works on TCP-only nodes, zero HTTP/2 DoH pool reset errors).
fn build_stable_redir_dns(ipv6: bool, encrypted_domestic_doh: bool) -> Value {
    let domestic_dns: Vec<Value> = if encrypted_domestic_doh {
        vec![
            Value::String("https://223.5.5.5/dns-query".into()),
            Value::String("https://1.12.12.12/dns-query".into()),
        ]
    } else {
        vec![
            Value::String("223.5.5.5".into()),
            Value::String("119.29.29.29".into()),
        ]
    };

    let mut policy = Mapping::new();
    for domain in [
        "+.lan",
        "+.local",
        "+.cn",
        "+.baidu.com",
        "+.qq.com",
        "+.weixin.qq.com",
        "+.taobao.com",
        "+.tmall.com",
        "+.jd.com",
        "+.bilibili.com",
        "+.zhihu.com",
        "+.douyin.com",
        "+.aliyun.com",
        "+.163.com",
        "+.weibo.com",
        "+.alipay.com",
        "+.msftconnecttest.com",
        "+.msftncsi.com",
    ] {
        policy.insert(
            Value::String(domain.into()),
            Value::Sequence(domestic_dns.clone()),
        );
    }

    let mut dns = Mapping::new();
    dns.insert(Value::String("enable".into()), Value::Bool(true));
    dns.insert(
        Value::String("cache-algorithm".into()),
        Value::String("arc".into()),
    );
    dns.insert(Value::String("prefer-h3".into()), Value::Bool(false));
    dns.insert(Value::String("ipv6".into()), Value::Bool(ipv6));
    dns.insert(
        Value::String("enhanced-mode".into()),
        Value::String("redir-host".into()),
    );
    dns.insert(Value::String("respect-rules".into()), Value::Bool(true));
    dns.insert(
        Value::String("default-nameserver".into()),
        Value::Sequence(vec![
            Value::String("223.5.5.5".into()),
            Value::String("119.29.29.29".into()),
        ]),
    );
    dns.insert(
        Value::String("proxy-server-nameserver".into()),
        Value::Sequence(domestic_dns.clone()),
    );
    dns.insert(
        Value::String("direct-nameserver".into()),
        Value::Sequence(domestic_dns),
    );
    dns.insert(
        Value::String("nameserver-policy".into()),
        Value::Mapping(policy),
    );
    dns.insert(
        Value::String("nameserver".into()),
        Value::Sequence(vec![
            Value::String("tcp://8.8.8.8".into()),
            Value::String("tcp://1.1.1.1".into()),
        ]),
    );
    Value::Mapping(dns)
}

fn ensure_sniffer(map: &mut Mapping) {
    let key = Value::String("sniffer".into());
    if map.contains_key(&key) {
        return;
    }
    let mut http_cfg = Mapping::new();
    http_cfg.insert(
        Value::String("ports".into()),
        Value::Sequence(vec![
            Value::Number(80.into()),
            Value::String("8080-8880".into()),
        ]),
    );
    http_cfg.insert(Value::String("override-destination".into()), Value::Bool(true));

    let mut tls_cfg = Mapping::new();
    tls_cfg.insert(
        Value::String("ports".into()),
        Value::Sequence(vec![Value::Number(443.into()), Value::Number(8443.into())]),
    );

    let mut quic_cfg = Mapping::new();
    quic_cfg.insert(
        Value::String("ports".into()),
        Value::Sequence(vec![Value::Number(443.into()), Value::Number(8443.into())]),
    );

    let mut sniff_map = Mapping::new();
    sniff_map.insert(Value::String("HTTP".into()), Value::Mapping(http_cfg));
    sniff_map.insert(Value::String("TLS".into()), Value::Mapping(tls_cfg));
    sniff_map.insert(Value::String("QUIC".into()), Value::Mapping(quic_cfg));

    let mut sniffer = Mapping::new();
    sniffer.insert(Value::String("enable".into()), Value::Bool(true));
    sniffer.insert(Value::String("force-dns-mapping".into()), Value::Bool(true));
    sniffer.insert(Value::String("parse-pure-ip".into()), Value::Bool(true));
    sniffer.insert(Value::String("override-destination".into()), Value::Bool(true));
    sniffer.insert(Value::String("sniff".into()), Value::Mapping(sniff_map));
    sniffer.insert(
        Value::String("skip-domain".into()),
        Value::Sequence(vec![
            Value::String("Mijia Cloud".into()),
            Value::String("+.push.apple.com".into()),
        ]),
    );
    map.insert(key, Value::Mapping(sniffer));
}

fn neutralize_auto_switch_groups(map: &mut Mapping, primary_group: &str) {
    let Some(Value::Sequence(groups)) = map.get_mut(Value::String("proxy-groups".into())) else {
        return;
    };

    let mut neutralized: HashSet<String> = HashSet::new();
    for g in groups.iter_mut() {
        let Some(gm) = g.as_mapping_mut() else { continue };
        let gname = gm
            .get(Value::String("name".into()))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if gname.is_empty() || gname == primary_group {
            continue;
        }
        let gtype = gm
            .get(Value::String("type".into()))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if matches!(
            gtype.to_ascii_lowercase().as_str(),
            "url-test" | "fallback" | "load-balance"
        ) {
            neutralized.insert(gname);
            gm.insert(Value::String("type".into()), Value::String("select".into()));
            for probe_key in [
                "url",
                "interval",
                "tolerance",
                "timeout",
                "lazy",
                "expected-status",
                "max-failed-times",
                "strategy",
            ] {
                gm.remove(Value::String(probe_key.into()));
            }
            gm.insert(
                Value::String("proxies".into()),
                Value::Sequence(vec![Value::String(primary_group.to_string())]),
            );
        }
    }

    if neutralized.is_empty() {
        return;
    }

    // Remove neutralized group names from remaining select groups so `auto_group -> primary_group`
    // can never form a dependency cycle in Mihomo.
    for g in groups.iter_mut() {
        let Some(gm) = g.as_mapping_mut() else { continue };
        let gname = gm
            .get(Value::String("name".into()))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if neutralized.contains(gname) {
            continue;
        }
        if let Some(Value::Sequence(proxies)) = gm.get_mut(Value::String("proxies".into())) {
            let had_any = !proxies.is_empty();
            proxies.retain(|v| v.as_str().is_none_or(|s| !neutralized.contains(s)));
            if had_any && proxies.is_empty() {
                proxies.push(Value::String("DIRECT".into()));
            }
        }
    }
}

fn harden_rule_providers(map: &mut Mapping, primary_group: &str) {
    let Some(Value::Mapping(providers)) = map.get_mut(Value::String("rule-providers".into())) else {
        return;
    };
    for (k, v) in providers.iter_mut() {
        let Some(pm) = v.as_mapping_mut() else { continue };
        let is_http = pm
            .get(Value::String("type".into()))
            .and_then(|t| t.as_str())
            .is_some_and(|t| t.eq_ignore_ascii_case("http"));
        if !is_http {
            continue;
        }
        let proxy_key = Value::String("proxy".into());
        if !pm.contains_key(&proxy_key) {
            pm.insert(proxy_key, Value::String(primary_group.to_string()));
        }
        let path_key = Value::String("path".into());
        if !pm.contains_key(&path_key) {
            let name = k.as_str().unwrap_or("ruleset");
            let safe: String = name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' })
                .collect();
            let ext = pm
                .get(Value::String("format".into()))
                .and_then(|f| f.as_str())
                .filter(|f| f.eq_ignore_ascii_case("mrs"))
                .map(|_| "mrs")
                .unwrap_or("yaml");
            pm.insert(path_key, Value::String(format!("./ruleset/{safe}.{ext}")));
        }
    }
}

fn rules_use_process_matching(map: &Mapping) -> bool {
    let Some(Value::Sequence(rules)) = map.get(Value::String("rules".into())) else {
        return false;
    };
    rules.iter().any(|r| {
        r.as_str().is_some_and(|s| {
            s.trim_start()
                .as_bytes()
                .get(..8)
                .is_some_and(|head| head.eq_ignore_ascii_case(b"PROCESS-"))
        })
    })
}

fn extract_nodes_from_mapping(map: &Mapping) -> Vec<NodeItem> {
    let Some(Value::Sequence(proxies)) = map.get(Value::String("proxies".into())) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut nodes = Vec::new();
    for item in proxies {
        let Value::Mapping(pm) = item else { continue };
        let Some(name) = pm
            .get(Value::String("name".into()))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if !seen.insert(name.to_string()) {
            continue;
        }
        let raw_type = pm
            .get(Value::String("type".into()))
            .and_then(|v| v.as_str())
            .unwrap_or("proxy");
        nodes.push(NodeItem {
            name: name.to_string(),
            protocol: short_protocol_badge(raw_type),
            region_code: infer_region_code(name),
            delay_ms: None,
            delay_failed: false,
        });
    }
    nodes
}

fn detect_or_inject_primary_group(map: &mut Mapping, nodes: &[NodeItem]) -> String {
    let node_names: HashSet<&str> = nodes.iter().map(|n| n.name.as_str()).collect();
    let preferred_hints = [
        "orbsi",
        "节点选择",
        "手动选择",
        "代理",
        "proxy",
        "select",
        "main",
        "si",
        "ai",
    ];

    if let Some(Value::Sequence(groups)) = map.get(Value::String("proxy-groups".into())) {
        let mut best: Option<(usize, String)> = None;
        for g in groups {
            let Value::Mapping(gm) = g else { continue };
            let gtype = gm
                .get(Value::String("type".into()))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !gtype.eq_ignore_ascii_case("select") {
                continue;
            }
            let Some(gname) = gm.get(Value::String("name".into())).and_then(|v| v.as_str()) else {
                continue;
            };
            let gproxies = gm
                .get(Value::String("proxies".into()))
                .and_then(|v| v.as_sequence());
            let direct_node_hits = gproxies
                .map(|seq| {
                    seq.iter()
                        .filter_map(|v| v.as_str())
                        .filter(|p| node_names.contains(*p))
                        .count()
                })
                .unwrap_or(0);
            if direct_node_hits == 0 {
                continue;
            }
            let lower = gname.to_lowercase();
            let hint_bonus = if preferred_hints.iter().any(|h| lower.contains(h)) {
                10_000
            } else {
                0
            };
            let score = hint_bonus + direct_node_hits;
            if best.as_ref().is_none_or(|(b, _)| score > *b) {
                best = Some((score, gname.to_string()));
            }
        }
        if let Some((_, chosen)) = best {
            return chosen;
        }
    }

    // Fallback for real-world airport YAMLs where the top `select` group (e.g. `节点选择`
    // referenced by `MATCH,节点选择`) only lists sub-groups like `[自动选择, 香港节点]` rather
    // than direct nodes: attach all direct nodes into that existing `select` group so clicking
    // any node in Orbsi actually routes traffic through it instead of creating an orphan group.
    let match_target: Option<String> = map
        .get(Value::String("rules".into()))
        .and_then(|v| v.as_sequence())
        .and_then(|rules| {
            rules.iter().rev().find_map(|r| {
                let s = r.as_str()?.trim();
                let rest = s
                    .strip_prefix("MATCH,")
                    .or_else(|| s.strip_prefix("match,"))?;
                let target = rest.split(',').next()?.trim();
                if target.is_empty()
                    || target.eq_ignore_ascii_case("DIRECT")
                    || target.eq_ignore_ascii_case("REJECT")
                {
                    None
                } else {
                    Some(target.to_string())
                }
            })
        });

    if let Some(Value::Sequence(groups)) = map.get_mut(Value::String("proxy-groups".into())) {
        let mut target_idx: Option<usize> = None;
        if let Some(ref mt) = match_target {
            target_idx = groups.iter().position(|g| {
                g.as_mapping().is_some_and(|gm| {
                    gm.get(Value::String("type".into()))
                        .and_then(|v| v.as_str())
                        .is_some_and(|t| t.eq_ignore_ascii_case("select"))
                        && gm
                            .get(Value::String("name".into()))
                            .and_then(|v| v.as_str())
                            == Some(mt.as_str())
                })
            });
        }
        if target_idx.is_none() {
            target_idx = groups.iter().position(|g| {
                g.as_mapping().is_some_and(|gm| {
                    gm.get(Value::String("type".into()))
                        .and_then(|v| v.as_str())
                        .is_some_and(|t| t.eq_ignore_ascii_case("select"))
                        && gm
                            .get(Value::String("name".into()))
                            .and_then(|v| v.as_str())
                            .is_some()
                })
            });
        }
        if let Some(idx) = target_idx {
            if let Some(gm) = groups[idx].as_mapping_mut() {
                let gname = gm
                    .get(Value::String("name".into()))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Orbsi")
                    .to_string();
                let key = Value::String("proxies".into());
                let entry = gm
                    .entry(key)
                    .or_insert_with(|| Value::Sequence(Vec::new()));
                if let Some(seq) = entry.as_sequence_mut() {
                    let existing: HashSet<String> = seq
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect();
                    for n in nodes {
                        if !existing.contains(&n.name) {
                            seq.push(Value::String(n.name.clone()));
                        }
                    }
                }
                return gname;
            }
        }
    }

    // No usable select group found -> inject a clean "Orbsi" select group with all nodes
    let mut group = Mapping::new();
    group.insert(Value::String("name".into()), Value::String("Orbsi".into()));
    group.insert(Value::String("type".into()), Value::String("select".into()));
    group.insert(
        Value::String("proxies".into()),
        Value::Sequence(
            nodes
                .iter()
                .map(|n| Value::String(n.name.clone()))
                .collect(),
        ),
    );
    let key = Value::String("proxy-groups".into());
    if let Some(Value::Sequence(seq)) = map.get_mut(&key) {
        seq.insert(0, Value::Mapping(group));
    } else {
        map.insert(key, Value::Sequence(vec![Value::Mapping(group)]));
    }
    "Orbsi".to_string()
}

fn ensure_rules_exist(map: &mut Mapping, primary_group: &str) {
    let key = Value::String("rules".into());
    let has_rules = map
        .get(&key)
        .and_then(|v| v.as_sequence())
        .is_some_and(|s| !s.is_empty());
    if has_rules {
        return;
    }
    let rules = vec![
        "IP-CIDR,127.0.0.0/8,DIRECT,no-resolve".to_string(),
        "IP-CIDR,10.0.0.0/8,DIRECT,no-resolve".to_string(),
        "IP-CIDR,172.16.0.0/12,DIRECT,no-resolve".to_string(),
        "IP-CIDR,192.168.0.0/16,DIRECT,no-resolve".to_string(),
        "DOMAIN-SUFFIX,local,DIRECT".to_string(),
        "DOMAIN-SUFFIX,lan,DIRECT".to_string(),
        format!("DOMAIN-SUFFIX,openai.com,{primary_group}"),
        format!("DOMAIN-SUFFIX,chatgpt.com,{primary_group}"),
        format!("DOMAIN-SUFFIX,oaistatic.com,{primary_group}"),
        format!("DOMAIN-SUFFIX,oaiusercontent.com,{primary_group}"),
        format!("DOMAIN-SUFFIX,anthropic.com,{primary_group}"),
        format!("DOMAIN-SUFFIX,claude.ai,{primary_group}"),
        format!("DOMAIN-SUFFIX,gemini.google.com,{primary_group}"),
        format!("DOMAIN-SUFFIX,googleapis.com,{primary_group}"),
        format!("DOMAIN-SUFFIX,google.com,{primary_group}"),
        format!("DOMAIN-SUFFIX,github.com,{primary_group}"),
        format!("DOMAIN-SUFFIX,githubusercontent.com,{primary_group}"),
        format!("DOMAIN-SUFFIX,huggingface.co,{primary_group}"),
        format!("DOMAIN-SUFFIX,x.ai,{primary_group}"),
        format!("DOMAIN-SUFFIX,cursor.sh,{primary_group}"),
        "DOMAIN-SUFFIX,cn,DIRECT".to_string(),
        "DOMAIN-SUFFIX,baidu.com,DIRECT".to_string(),
        "DOMAIN-SUFFIX,qq.com,DIRECT".to_string(),
        "DOMAIN-SUFFIX,weixin.qq.com,DIRECT".to_string(),
        "DOMAIN-SUFFIX,taobao.com,DIRECT".to_string(),
        "DOMAIN-SUFFIX,jd.com,DIRECT".to_string(),
        "DOMAIN-SUFFIX,bilibili.com,DIRECT".to_string(),
        "DOMAIN-SUFFIX,zhihu.com,DIRECT".to_string(),
        "DOMAIN-SUFFIX,douyin.com,DIRECT".to_string(),
        "DOMAIN-SUFFIX,aliyun.com,DIRECT".to_string(),
        format!("MATCH,{primary_group}"),
    ];
    map.insert(
        key,
        Value::Sequence(rules.into_iter().map(Value::String).collect()),
    );
}

fn promote_selected_node(map: &mut Mapping, group_name: &str, selected_node: &str) {
    let Some(Value::Sequence(groups)) = map.get_mut(Value::String("proxy-groups".into())) else {
        return;
    };
    for g in groups {
        let Value::Mapping(gm) = g else { continue };
        let is_target = gm
            .get(Value::String("name".into()))
            .and_then(|v| v.as_str())
            .is_some_and(|n| n == group_name);
        if !is_target {
            continue;
        }
        if let Some(Value::Sequence(proxies)) = gm.get_mut(Value::String("proxies".into())) {
            if let Some(pos) = proxies
                .iter()
                .position(|v| v.as_str() == Some(selected_node))
            {
                let item = proxies.remove(pos);
                proxies.insert(0, item);
            } else {
                proxies.insert(0, Value::String(selected_node.to_string()));
            }
        }
    }
}

pub fn short_protocol_badge(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "hysteria2" | "hy2" => "HY2".into(),
        "hysteria" => "HY1".into(),
        "vless" => "VLESS".into(),
        "vmess" => "VMess".into(),
        "ss" | "shadowsocks" => "SS".into(),
        "ssr" => "SSR".into(),
        "trojan" => "Trojan".into(),
        "tuic" => "TUIC".into(),
        "wireguard" | "wg" => "WG".into(),
        "anytls" => "AnyTLS".into(),
        "socks5" => "SOCKS".into(),
        "http" => "HTTP".into(),
        other => other.to_ascii_uppercase(),
    }
}

/// Infers an ISO-like region code from a node name so the compact World Map can place a live beacon.
pub fn infer_region_code(name: &str) -> String {
    let lower = name.to_lowercase();
    let checks: &[(&str, &[&str])] = &[
        ("JP", &["日本", "东京", "大阪", "tokyo", "osaka", "japan", "🇯🇵"]),
        ("SG", &["新加坡", "狮城", "singapore", "🇸🇬"]),
        ("HK", &["香港", "hong kong", "hongkong", "🇭🇰"]),
        ("TW", &["台湾", "台北", "高雄", "taiwan", "taipei", "🇹🇼"]),
        ("KR", &["韩国", "首尔", "korea", "seoul", "🇰🇷"]),
        ("US", &["美国", "硅谷", "洛杉矶", "西雅图", "纽约", "圣何塞", "芝加哥", "达拉斯", "united states", "usa", "silicon", "los angeles", "seattle", "new york", "san jose", "🇺🇸"]),
        ("UK", &["英国", "伦敦", "london", "united kingdom", "britain", "🇬🇧"]),
        ("DE", &["德国", "法兰克福", "germany", "frankfurt", "🇩🇪"]),
        ("FR", &["法国", "巴黎", "france", "paris", "🇫🇷"]),
        ("NL", &["荷兰", "阿姆斯特丹", "netherlands", "amsterdam", "🇳🇱"]),
        ("CA", &["加拿大", "多伦多", "温哥华", "canada", "toronto", "🇨🇦"]),
        ("AU", &["澳大利亚", "澳洲", "悉尼", "墨尔本", "australia", "sydney", "🇦🇺"]),
        ("IN", &["印度", "孟买", "india", "mumbai", "🇮🇳"]),
    ];
    for &(code, kws) in checks {
        if kws.iter().any(|k| lower.contains(k)) {
            return code.to_string();
        }
    }
    // Fallback token checks for isolated 2-letter codes like "US 01", "[JP]", "SG-2"
    for token in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        match token {
            "jp" => return "JP".into(),
            "sg" => return "SG".into(),
            "hk" => return "HK".into(),
            "tw" => return "TW".into(),
            "kr" => return "KR".into(),
            "us" => return "US".into(),
            "uk" | "gb" => return "UK".into(),
            "de" => return "DE".into(),
            "fr" => return "FR".into(),
            "nl" => return "NL".into(),
            "ca" => return "CA".into(),
            "au" => return "AU".into(),
            "in" => return "IN".into(),
            _ => {}
        }
    }
    "GLOBAL".to_string()
}

pub fn looks_like_proxy_uri_list(s: &str) -> bool {
    let schemes = [
        "ss://",
        "vmess://",
        "vless://",
        "trojan://",
        "hysteria2://",
        "hy2://",
        "tuic://",
    ];
    s.lines()
        .take(5)
        .any(|line| schemes.iter().any(|p| line.trim().starts_with(p)))
}

pub fn decode_percent_utf8(s: &str) -> String {
    percent_decode_simple(s)
}

pub fn decode_base64_utf8(input: &str) -> Option<String> {
    try_decode_base64_text(input)
}

fn try_decode_base64_text(input: &str) -> Option<String> {
    let compact: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() < 8 {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&compact)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&compact))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(&compact))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&compact))
        .ok()?;
    String::from_utf8(decoded).ok()
}

fn parse_uri_lines(text: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut used_names = HashSet::new();
    let mut idx = 1usize;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(mut node) = parse_single_uri(line, idx) {
            if let Some(base_name) = node
                .get(Value::String("name".into()))
                .and_then(|v| v.as_str())
                .map(str::to_string)
            {
                let unique = deduplicate_name(&base_name, &mut used_names);
                if unique != base_name {
                    node.insert("name".into(), unique.into());
                }
            }
            out.push(Value::Mapping(node));
            idx += 1;
        }
    }
    out
}

fn deduplicate_name(base: &str, used: &mut HashSet<String>) -> String {
    if used.insert(base.to_string()) {
        return base.to_string();
    }
    let mut n = 2usize;
    loop {
        let cand = format!("{base} ({n})");
        if used.insert(cand.clone()) {
            return cand;
        }
        n += 1;
    }
}

fn is_truthy_flag(v: &str) -> bool {
    matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes")
}

fn split_alpn_list(v: &str) -> Vec<Value> {
    v.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| Value::String(s.to_string()))
        .collect()
}

fn insert_transport_opts(
    m: &mut Mapping,
    network: &str,
    path: Option<&str>,
    host: Option<&str>,
    service_name: Option<&str>,
) {
    match network.to_ascii_lowercase().as_str() {
        "ws" | "httpupgrade" => {
            m.insert("network".into(), "ws".into());
            let mut ws = Mapping::new();
            ws.insert(
                "path".into(),
                path.filter(|s| !s.is_empty()).unwrap_or("/").into(),
            );
            if let Some(h) = host.filter(|s| !s.is_empty()) {
                let mut headers = Mapping::new();
                headers.insert("Host".into(), h.into());
                ws.insert("headers".into(), Value::Mapping(headers));
            }
            if network.eq_ignore_ascii_case("httpupgrade") {
                ws.insert("v2ray-http-upgrade".into(), Value::Bool(true));
            }
            m.insert("ws-opts".into(), Value::Mapping(ws));
        }
        "grpc" => {
            m.insert("network".into(), "grpc".into());
            if let Some(sn) = service_name
                .or(path)
                .filter(|s| !s.is_empty())
                .map(|s| s.trim_start_matches('/'))
            {
                let mut grpc = Mapping::new();
                grpc.insert("grpc-service-name".into(), sn.into());
                m.insert("grpc-opts".into(), Value::Mapping(grpc));
            }
        }
        "h2" | "http" => {
            m.insert("network".into(), network.to_ascii_lowercase().into());
        }
        _ => {}
    }
}

fn parse_single_uri(line: &str, idx: usize) -> Option<Mapping> {
    if let Some(rest) = line.strip_prefix("vmess://") {
        let json_str = try_decode_base64_text(rest)?;
        let v: serde_json::Value = serde_json::from_str(&json_str).ok()?;
        let server = v.get("add")?.as_str()?.trim().to_string();
        let port = v
            .get("port")
            .and_then(|p| p.as_u64().or_else(|| p.as_str().and_then(|s| s.parse().ok())))?;
        let uuid = v.get("id")?.as_str()?.trim().to_string();
        let aid = v
            .get("aid")
            .and_then(|a| a.as_u64().or_else(|| a.as_str().and_then(|s| s.parse().ok())))
            .unwrap_or(0);
        let cipher = v
            .get("scy")
            .and_then(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("auto");
        let name = v
            .get("ps")
            .and_then(|s| s.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("VMess {idx:02}"));
        let mut m = Mapping::new();
        m.insert("name".into(), name.into());
        m.insert("type".into(), "vmess".into());
        m.insert("server".into(), server.into());
        m.insert("port".into(), Value::Number(port.into()));
        m.insert("uuid".into(), uuid.into());
        m.insert("alterId".into(), Value::Number(aid.into()));
        m.insert("cipher".into(), cipher.into());
        m.insert("udp".into(), Value::Bool(true));

        let tls_on = v
            .get("tls")
            .and_then(|t| t.as_str())
            .is_some_and(|t| t.eq_ignore_ascii_case("tls"));
        let host = v.get("host").and_then(|s| s.as_str()).map(str::trim);
        let sni = v
            .get("sni")
            .and_then(|s| s.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let path = v.get("path").and_then(|s| s.as_str()).map(str::trim);
        if tls_on {
            m.insert("tls".into(), Value::Bool(true));
            if let Some(sn) = sni.or(host.filter(|s| !s.is_empty())) {
                m.insert("servername".into(), sn.into());
            }
        }
        if let Some(fp) = v.get("fp").and_then(|s| s.as_str()).filter(|s| !s.is_empty()) {
            m.insert("client-fingerprint".into(), fp.into());
        }
        if let Some(alpn) = v.get("alpn").and_then(|s| s.as_str()) {
            let list = split_alpn_list(alpn);
            if !list.is_empty() {
                m.insert("alpn".into(), Value::Sequence(list));
            }
        }
        if let Some(net) = v.get("net").and_then(|s| s.as_str()) {
            insert_transport_opts(&mut m, net, path, host, path);
        }
        return Some(m);
    }

    // Support legacy full-base64 Shadowsocks URIs: ss://<base64(method:pass@host:port)>#name
    if let Some(rest) = line.strip_prefix("ss://") {
        let (main_part, frag_part) = rest.split_once('#').unwrap_or((rest, ""));
        if !main_part.contains('@') {
            if let Some(decoded) = try_decode_base64_text(main_part) {
                if let Some((creds, host_port)) = decoded.rsplit_once('@') {
                    if let Some((cipher, password)) = creds.split_once(':') {
                        if let Some((host, port_str)) = host_port.rsplit_once(':') {
                            if let Ok(port) = port_str.parse::<u64>() {
                                let name = if frag_part.is_empty() {
                                    format!("SS {idx:02}")
                                } else {
                                    percent_decode_simple(frag_part)
                                };
                                let mut m = Mapping::new();
                                m.insert("name".into(), name.into());
                                m.insert("type".into(), "ss".into());
                                m.insert("server".into(), host.trim_matches(['[', ']']).into());
                                m.insert("port".into(), Value::Number(port.into()));
                                m.insert("cipher".into(), cipher.into());
                                m.insert("password".into(), password.into());
                                m.insert("udp".into(), Value::Bool(true));
                                return Some(m);
                            }
                        }
                    }
                }
            }
        }
    }

    let url = Url::parse(line).ok()?;
    let scheme = url.scheme().to_ascii_lowercase();
    let host = url.host_str()?.trim_matches(['[', ']']).to_string();
    let port = url.port().unwrap_or(443);
    let fragment = url
        .fragment()
        .map(percent_decode_simple)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("{} {idx:02}", short_protocol_badge(&scheme)));

    let query_get = |name: &str| -> Option<String> {
        url.query_pairs()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.into_owned())
            .filter(|v| !v.is_empty())
    };

    match scheme.as_str() {
        "vless" => {
            let mut m = Mapping::new();
            m.insert("name".into(), fragment.into());
            m.insert("type".into(), "vless".into());
            m.insert("server".into(), host.into());
            m.insert("port".into(), Value::Number(port.into()));
            m.insert("uuid".into(), percent_decode_simple(url.username()).into());
            m.insert("udp".into(), Value::Bool(true));

            let security = query_get("security").unwrap_or_default();
            if security.eq_ignore_ascii_case("tls") || security.eq_ignore_ascii_case("reality") {
                m.insert("tls".into(), Value::Bool(true));
            }
            if security.eq_ignore_ascii_case("reality") {
                if let Some(pbk) = query_get("pbk") {
                    let mut ropts = Mapping::new();
                    ropts.insert("public-key".into(), pbk.into());
                    if let Some(sid) = query_get("sid") {
                        ropts.insert("short-id".into(), sid.into());
                    }
                    m.insert("reality-opts".into(), Value::Mapping(ropts));
                }
            }
            if let Some(sni) = query_get("sni") {
                m.insert("servername".into(), sni.into());
            }
            if let Some(flow) = query_get("flow") {
                m.insert("flow".into(), flow.into());
            }
            if let Some(fp) = query_get("fp") {
                m.insert("client-fingerprint".into(), fp.into());
            }
            if let Some(alpn) = query_get("alpn") {
                let list = split_alpn_list(&alpn);
                if !list.is_empty() {
                    m.insert("alpn".into(), Value::Sequence(list));
                }
            }
            if query_get("allowInsecure")
                .or_else(|| query_get("insecure"))
                .is_some_and(|v| is_truthy_flag(&v))
            {
                m.insert("skip-cert-verify".into(), Value::Bool(true));
            }
            if let Some(net) = query_get("type") {
                let path = query_get("path");
                let ws_host = query_get("host");
                let service_name = query_get("serviceName");
                insert_transport_opts(
                    &mut m,
                    &net,
                    path.as_deref(),
                    ws_host.as_deref(),
                    service_name.as_deref(),
                );
            }
            Some(m)
        }
        "trojan" => {
            let mut m = Mapping::new();
            m.insert("name".into(), fragment.into());
            m.insert("type".into(), "trojan".into());
            m.insert("server".into(), host.into());
            m.insert("port".into(), Value::Number(port.into()));
            m.insert("password".into(), percent_decode_simple(url.username()).into());
            m.insert("udp".into(), Value::Bool(true));
            if let Some(sni) = query_get("sni").or_else(|| query_get("peer")) {
                m.insert("sni".into(), sni.into());
            }
            if let Some(fp) = query_get("fp") {
                m.insert("client-fingerprint".into(), fp.into());
            }
            if let Some(alpn) = query_get("alpn") {
                let list = split_alpn_list(&alpn);
                if !list.is_empty() {
                    m.insert("alpn".into(), Value::Sequence(list));
                }
            }
            if query_get("allowInsecure")
                .or_else(|| query_get("insecure"))
                .is_some_and(|v| is_truthy_flag(&v))
            {
                m.insert("skip-cert-verify".into(), Value::Bool(true));
            }
            if let Some(net) = query_get("type") {
                let path = query_get("path");
                let ws_host = query_get("host");
                let service_name = query_get("serviceName");
                insert_transport_opts(
                    &mut m,
                    &net,
                    path.as_deref(),
                    ws_host.as_deref(),
                    service_name.as_deref(),
                );
            }
            Some(m)
        }
        "hysteria2" | "hy2" => {
            let mut m = Mapping::new();
            m.insert("name".into(), fragment.into());
            m.insert("type".into(), "hysteria2".into());
            m.insert("server".into(), host.into());
            m.insert("port".into(), Value::Number(port.into()));
            m.insert("password".into(), percent_decode_simple(url.username()).into());
            if let Some(sni) = query_get("sni") {
                m.insert("sni".into(), sni.into());
            }
            if let Some(mport) = query_get("mport") {
                m.insert("ports".into(), mport.into());
            }
            if let Some(obfs) = query_get("obfs") {
                m.insert("obfs".into(), obfs.into());
                if let Some(obfs_pw) = query_get("obfs-password") {
                    m.insert("obfs-password".into(), obfs_pw.into());
                }
            }
            if let Some(alpn) = query_get("alpn") {
                let list = split_alpn_list(&alpn);
                if !list.is_empty() {
                    m.insert("alpn".into(), Value::Sequence(list));
                }
            }
            if query_get("insecure")
                .or_else(|| query_get("allowInsecure"))
                .is_some_and(|v| is_truthy_flag(&v))
            {
                m.insert("skip-cert-verify".into(), Value::Bool(true));
            }
            Some(m)
        }
        "tuic" => {
            let mut m = Mapping::new();
            m.insert("name".into(), fragment.into());
            m.insert("type".into(), "tuic".into());
            m.insert("server".into(), host.into());
            m.insert("port".into(), Value::Number(port.into()));
            m.insert("uuid".into(), percent_decode_simple(url.username()).into());
            if let Some(pw) = url.password() {
                m.insert("password".into(), percent_decode_simple(pw).into());
            }
            m.insert("udp".into(), Value::Bool(true));
            if let Some(sni) = query_get("sni") {
                m.insert("sni".into(), sni.into());
            }
            if let Some(cc) = query_get("congestion_control") {
                m.insert("congestion-controller".into(), cc.into());
            }
            if let Some(urm) = query_get("udp_relay_mode") {
                m.insert("udp-relay-mode".into(), urm.into());
            }
            if let Some(alpn) = query_get("alpn") {
                let list = split_alpn_list(&alpn);
                if !list.is_empty() {
                    m.insert("alpn".into(), Value::Sequence(list));
                }
            }
            if query_get("allow_insecure")
                .or_else(|| query_get("insecure"))
                .is_some_and(|v| is_truthy_flag(&v))
            {
                m.insert("skip-cert-verify".into(), Value::Bool(true));
            }
            Some(m)
        }
        "ss" => {
            let (cipher, password) = if let Some(pw) = url.password() {
                (
                    percent_decode_simple(url.username()),
                    percent_decode_simple(pw),
                )
            } else if let Some(dec) =
                try_decode_base64_text(&percent_decode_simple(url.username()))
            {
                let (c, p) = dec.split_once(':')?;
                (c.to_string(), p.to_string())
            } else {
                return None;
            };
            let mut m = Mapping::new();
            m.insert("name".into(), fragment.into());
            m.insert("type".into(), "ss".into());
            m.insert("server".into(), host.into());
            m.insert("port".into(), Value::Number(port.into()));
            m.insert("cipher".into(), cipher.into());
            m.insert("password".into(), password.into());
            m.insert("udp".into(), Value::Bool(true));
            Some(m)
        }
        _ => None,
    }
}

fn percent_decode_simple(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_YAML: &str = r#"
dns:
  enable: false
  listen: 127.0.0.1:1053
  nameserver:
    - 8.8.8.8
proxies:
  - name: "日本 · 东京 01"
    type: hysteria2
    server: jp.example.com
    port: 443
    password: secret
  - name: "美国 · 硅谷 02"
    type: vless
    server: us.example.com
    port: 443
    uuid: 11111111-2222-3333-4444-555555555555
proxy-groups:
  - name: "节点选择"
    type: select
    proxies:
      - "日本 · 东京 01"
      - "美国 · 硅谷 02"
rules:
  - MATCH,节点选择
"#;

    #[test]
    fn default_preserves_yaml_dns_and_disables_ipv6_and_uses_pure_tun() {
        let res = build_runtime_config(
            SAMPLE_YAML,
            &RuntimeConfigOptions {
                controller_addr: "127.0.0.1:19090".into(),
                controller_secret: "tok".into(),
                mode: ProxyMode::Rule,
                override_dns: false,
                ipv6: false,
                tun_enable: true,
                selected_node: Some("美国 · 硅谷 02".into()),
                global_rules_yaml: None,
            },
        )
        .expect("build runtime");

        assert_eq!(res.primary_group, "节点选择");
        assert_eq!(res.nodes.len(), 2);
        assert_eq!(res.nodes[0].protocol, "HY2");
        assert_eq!(res.nodes[0].region_code, "JP");
        assert_eq!(res.nodes[1].region_code, "US");

        let parsed: Value = serde_yaml_ng::from_str(&res.yaml).unwrap();
        assert_eq!(parsed["ipv6"].as_bool(), Some(false));
        assert_eq!(parsed["mixed-port"].as_u64(), Some(0));
        assert_eq!(parsed["tun"]["enable"].as_bool(), Some(true));
        assert_eq!(parsed["tun"]["device"].as_str(), Some("Orbsi"));
        let route_excludes = parsed["tun"]["route-exclude-address"]
            .as_sequence()
            .expect("TUN route exclusions");
        assert!(route_excludes
            .iter()
            .any(|address| address.as_str() == Some("255.255.255.255/32")));
        assert_eq!(parsed["dns"]["enable"].as_bool(), Some(true));
        // DNS preserved from user YAML (8.8.8.8 still present, NOT overwritten with alidns)
        let ns = parsed["dns"]["nameserver"][0].as_str();
        assert_eq!(ns, Some("8.8.8.8"));
        assert!(parsed["dns"]["listen"].is_null());
        // Selected node promoted to index 0
        assert_eq!(
            parsed["proxy-groups"][0]["proxies"][0].as_str(),
            Some("美国 · 硅谷 02")
        );
    }

    #[test]
    fn override_dns_true_injects_orbsi_redir_host_doh_and_sniffer() {
        let res = build_runtime_config(
            SAMPLE_YAML,
            &RuntimeConfigOptions {
                controller_addr: "127.0.0.1:19090".into(),
                controller_secret: "tok".into(),
                mode: ProxyMode::Global,
                override_dns: true,
                ipv6: true,
                tun_enable: true,
                selected_node: None,
                global_rules_yaml: None,
            },
        )
        .expect("build runtime");

        let parsed: Value = serde_yaml_ng::from_str(&res.yaml).unwrap();
        assert_eq!(parsed["mode"].as_str(), Some("global"));
        assert_eq!(parsed["ipv6"].as_bool(), Some(true));
        assert_eq!(parsed["dns"]["ipv6"].as_bool(), Some(true));
        assert_eq!(parsed["dns"]["enhanced-mode"].as_str(), Some("redir-host"));
        assert_eq!(parsed["dns"]["respect-rules"].as_bool(), Some(true));
        assert_eq!(
            parsed["dns"]["direct-nameserver"][0].as_str(),
            Some("https://223.5.5.5/dns-query")
        );
        assert_eq!(parsed["dns"]["nameserver"][0].as_str(), Some("tcp://8.8.8.8"));
        assert_eq!(parsed["sniffer"]["enable"].as_bool(), Some(true));
        assert_eq!(parsed["tun"]["stack"].as_str(), Some("system"));
        assert_eq!(parsed["tun"]["mtu"].as_u64(), Some(1500));
        assert_eq!(parsed["find-process-mode"].as_str(), Some("off"));
        assert_eq!(parsed["geodata-loader"].as_str(), Some("memconservative"));
        assert_eq!(parsed["profile"]["store-selected"].as_bool(), Some(false));
        assert_eq!(parsed["profile"]["store-fake-ip"].as_bool(), Some(false));
    }

    #[test]
    fn base64_uri_subscription_parses_cleanly() {
        let uris = "hysteria2://pass@jp.example.com:443?sni=jp.example.com#%E6%97%A5%E6%9C%AC%E4%B8%9C%E4%BA%AC\ntrojan://pw@sg.example.com:443#Singapore%2001\n";
        let b64 = base64::engine::general_purpose::STANDARD.encode(uris);
        let parsed = parse_subscription_content(&b64).expect("parse b64");
        assert_eq!(parsed.primary_group, "Orbsi");
        assert_eq!(parsed.nodes.len(), 2);
        assert_eq!(parsed.nodes[0].name, "日本东京");
        assert_eq!(parsed.nodes[0].protocol, "HY2");
        assert_eq!(parsed.nodes[0].region_code, "JP");
        assert_eq!(parsed.nodes[1].name, "Singapore 01");
        assert_eq!(parsed.nodes[1].protocol, "Trojan");
        assert_eq!(parsed.nodes[1].region_code, "SG");
    }

    #[test]
    fn parses_vless_reality_ws_vmess_trojan_grpc_hy2_obfs_tuic_and_legacy_ss() {
        let vmess_json = r#"{"v":"2","ps":"新加坡 WS","add":"sg.example.com","port":"443","id":"11111111-2222-3333-4444-555555555555","aid":"0","scy":"auto","net":"ws","host":"cdn.example.com","path":"/ws","tls":"tls","sni":"sg.example.com","fp":"chrome"}"#;
        let vmess_b64 = base64::engine::general_purpose::STANDARD.encode(vmess_json);
        let ss_legacy_b64 = base64::engine::general_purpose::STANDARD
            .encode("aes-256-gcm:mysecret@hk.example.com:8388");

        let uris = format!(
            concat!(
                "vless://11111111-2222-3333-4444-555555555555@jp.example.com:443?security=reality&sni=www.microsoft.com&fp=chrome&pbk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&sid=1a2b&flow=xtls-rprx-vision&type=tcp#%E6%97%A5%E6%9C%AC%20REALITY\n",
                "vmess://{vmess}\n",
                "trojan://trpass@us.example.com:443?sni=us.example.com&type=grpc&serviceName=tun&allowInsecure=1#US%20gRPC\n",
                "hy2://hypass@de.example.com:443?sni=de.example.com&obfs=salamander&obfs-password=obfspw&insecure=1&mport=20000-30000#DE%20HY2\n",
                "tuic://11111111-2222-3333-4444-555555555555:tuicpw@uk.example.com:443?sni=uk.example.com&congestion_control=bbr&udp_relay_mode=native&alpn=h3#UK%20TUIC\n",
                "ss://{ss_legacy}#HK%20SS\n",
                "ss://{ss_legacy}#HK%20SS\n"
            ),
            vmess = vmess_b64,
            ss_legacy = ss_legacy_b64,
        );

        let parsed = parse_subscription_content(&uris).expect("parse multi-protocol uris");
        assert_eq!(parsed.nodes.len(), 7);
        assert_eq!(parsed.nodes[0].name, "日本 REALITY");
        assert_eq!(parsed.nodes[4].protocol, "TUIC");
        assert_eq!(parsed.nodes[5].name, "HK SS");
        assert_eq!(parsed.nodes[6].name, "HK SS (2)");

        let yaml: Value = serde_yaml_ng::from_str(&parsed.normalized_yaml).unwrap();
        let proxies = yaml["proxies"].as_sequence().unwrap();
        assert_eq!(
            proxies[0]["reality-opts"]["public-key"].as_str(),
            Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")
        );
        assert_eq!(proxies[0]["reality-opts"]["short-id"].as_str(), Some("1a2b"));
        assert_eq!(proxies[0]["client-fingerprint"].as_str(), Some("chrome"));
        assert_eq!(proxies[1]["ws-opts"]["path"].as_str(), Some("/ws"));
        assert_eq!(proxies[1]["ws-opts"]["headers"]["Host"].as_str(), Some("cdn.example.com"));
        assert_eq!(proxies[2]["grpc-opts"]["grpc-service-name"].as_str(), Some("tun"));
        assert_eq!(proxies[2]["skip-cert-verify"].as_bool(), Some(true));
        assert_eq!(proxies[3]["obfs"].as_str(), Some("salamander"));
        assert_eq!(proxies[3]["obfs-password"].as_str(), Some("obfspw"));
        assert_eq!(proxies[3]["ports"].as_str(), Some("20000-30000"));
        assert_eq!(proxies[4]["congestion-controller"].as_str(), Some("bbr"));
        assert_eq!(proxies[5]["cipher"].as_str(), Some("aes-256-gcm"));
    }

    #[test]
    fn nested_airport_select_group_attaches_direct_nodes_without_orphan_group() {
        let airport_yaml = r#"
proxies:
  - name: "香港 01"
    type: ss
    server: hk.example.com
    port: 443
    cipher: aes-128-gcm
    password: pass
  - name: "日本 01"
    type: trojan
    server: jp.example.com
    port: 443
    password: pass
proxy-groups:
  - name: "节点选择"
    type: select
    proxies:
      - "自动选择"
  - name: "自动选择"
    type: url-test
    proxies:
      - "香港 01"
      - "日本 01"
    url: http://www.gstatic.com/generate_204
    interval: 300
rules:
  - MATCH,节点选择
"#;
        let built = build_runtime_config(
            airport_yaml,
            &RuntimeConfigOptions {
                controller_addr: "127.0.0.1:19091".into(),
                controller_secret: "sec".into(),
                mode: ProxyMode::Rule,
                override_dns: false,
                ipv6: false,
                tun_enable: true,
                selected_node: Some("日本 01".into()),
                global_rules_yaml: None,
            },
        )
        .expect("build airport runtime");

        assert_eq!(built.primary_group, "节点选择");
        let parsed: Value = serde_yaml_ng::from_str(&built.yaml).unwrap();
        let top_proxies = parsed["proxy-groups"][0]["proxies"].as_sequence().unwrap();
        assert_eq!(top_proxies[0].as_str(), Some("日本 01"));
        assert!(top_proxies.iter().any(|v| v.as_str() == Some("香港 01")));
        // Auto-switch url-test group neutralized to passive select pointing to primary_group,
        // and removed from primary_group to prevent cycles!
        assert!(!top_proxies.iter().any(|v| v.as_str() == Some("自动选择")));
        assert_eq!(parsed["proxy-groups"][1]["type"].as_str(), Some("select"));
        assert!(parsed["proxy-groups"][1]["interval"].is_null());
        assert_eq!(
            parsed["proxy-groups"][1]["proxies"][0].as_str(),
            Some("节点选择")
        );
        // Airport YAML with no dns block receives Orbsi's redir-host DNS + sniffer
        assert_eq!(parsed["dns"]["enhanced-mode"].as_str(), Some("redir-host"));
        assert_eq!(parsed["sniffer"]["enable"].as_bool(), Some(true));
    }

    #[test]
    fn probe_strips_rule_providers_and_tun_routes_them_via_primary_group() {
        let yaml_with_rp = r#"
proxies:
  - { name: "US 01", type: vless, server: us.example.com, port: 443, uuid: 11111111-1111-1111-1111-111111111111 }
proxy-groups:
  - { name: "节点选择", type: select, proxies: ["US 01"] }
rule-providers:
  cn:
    type: http
    behavior: domain
    format: mrs
    url: https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/meta/geo/geosite/cn.mrs
rules:
  - RULE-SET,cn,DIRECT
  - MATCH,节点选择
"#;
        let tun_cfg = build_runtime_config(
            yaml_with_rp,
            &RuntimeConfigOptions {
                controller_addr: "127.0.0.1:0".into(),
                controller_secret: "s".into(),
                mode: ProxyMode::Rule,
                override_dns: false,
                ipv6: false,
                tun_enable: true,
                selected_node: Some("US 01".into()),
                global_rules_yaml: None,
            },
        )
        .unwrap();
        let tun_v: Value = serde_yaml_ng::from_str(&tun_cfg.yaml).unwrap();
        assert_eq!(tun_v["rule-providers"]["cn"]["proxy"].as_str(), Some("节点选择"));
        assert_eq!(
            tun_v["rule-providers"]["cn"]["path"].as_str(),
            Some("./ruleset/cn.mrs")
        );

        let probe_cfg = build_runtime_config(
            yaml_with_rp,
            &RuntimeConfigOptions {
                controller_addr: "127.0.0.1:0".into(),
                controller_secret: "s".into(),
                mode: ProxyMode::Rule,
                override_dns: false,
                ipv6: false,
                tun_enable: false,
                selected_node: None,
                global_rules_yaml: None,
            },
        )
        .unwrap();
        let probe_v: Value = serde_yaml_ng::from_str(&probe_cfg.yaml).unwrap();
        assert!(probe_v["rule-providers"].is_null());
        assert_eq!(probe_v["rules"][0].as_str(), Some("MATCH,DIRECT"));
    }

    #[test]
    fn real_mihomo_binary_validates_generated_runtime_configs() {
        let mihomo = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("core")
            .join("mihomo.exe");
        if !mihomo.is_file() {
            return;
        }
        let tmp_dir = std::env::temp_dir().join(format!("orbsi-mihomo-check-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);

        for (override_dns, ipv6, use_global) in [
            (false, false, false),
            (false, false, true),
            (true, false, true),
            (true, true, true),
        ] {
            let built = build_runtime_config(
                SAMPLE_YAML,
                &RuntimeConfigOptions {
                    controller_addr: "127.0.0.1:0".into(),
                    controller_secret: "test-sec".into(),
                    mode: ProxyMode::Rule,
                    override_dns,
                    ipv6,
                    tun_enable: true,
                    selected_node: Some("日本 · 东京 01".into()),
                    global_rules_yaml: use_global
                        .then(|| crate::global_rules::DEFAULT_GLOBAL_RULES_YAML.to_string()),
                },
            )
            .expect("build runtime yaml");

            let cfg_path = tmp_dir.join(format!("cfg_{override_dns}_{ipv6}_{use_global}.yaml"));
            std::fs::write(&cfg_path, built.yaml.as_bytes()).expect("write tmp cfg");
            let out = std::process::Command::new(&mihomo)
                .arg("-t")
                .arg("-d")
                .arg(&tmp_dir)
                .arg("-f")
                .arg(&cfg_path)
                .output()
                .expect("run mihomo -t");
            let combined = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(
                out.status.success(),
                "mihomo -t rejected config (override_dns={override_dns}, ipv6={ipv6}):\n{combined}\nYAML:\n{}",
                built.yaml
            );
        }
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
