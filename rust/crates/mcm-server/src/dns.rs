use crate::auth::User;
use crate::error::ApiError;
use crate::servers::{ServerStore, check_server_perm};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

const CLOUDFLARE_API: &str = "https://api.cloudflare.com/client/v4";
const PORKBUN_API: &str = "https://api.porkbun.com/api/json/v3";
const DIGITALOCEAN_API: &str = "https://api.digitalocean.com/v2";
const ROUTE53_API: &str = "https://route53.amazonaws.com/2013-04-01";

#[derive(Debug, Clone, Serialize)]
pub struct DnsRecord {
    pub provider: String,
    pub server_id: String,
    pub record_id: String,
    pub name: String,
    pub subdomain: String,
    pub target: String,
    pub port: i64,
    pub priority: i64,
    pub weight: i64,
    pub ttl: i64,
    pub zone: String,
    pub updated_at: String,
}

impl DnsRecord {
    pub fn join_address(&self) -> String {
        let parts: Vec<&str> = self.name.split('.').collect();
        if parts.len() > 2 && parts[0].starts_with('_') && parts[1].starts_with('_') {
            parts[2..].join(".")
        } else {
            self.name.clone()
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DnsConfigPublic {
    pub provider: String,
    pub configured: bool,
    pub publish: bool,
    pub domain: String,
    pub zone: String,
    pub has_token: bool,
    pub host: String,
    pub service: String,
    pub proto: String,
    pub ttl: i64,
    pub priority: i64,
    pub weight: i64,
}

#[derive(Debug, Clone)]
struct DnsRuntimeConfig {
    provider: String,
    publish: bool,
    domain: String,
    zone: String,
    api_token: String,
    api_secret: String,
    session_token: String,
    host: String,
    service: String,
    proto: String,
    ttl: i64,
    priority: i64,
    weight: i64,
}

impl DnsRuntimeConfig {
    fn is_configured(&self) -> bool {
        let has_creds = match self.provider.as_str() {
            "porkbun" | "route53" => !self.api_token.is_empty() && !self.api_secret.is_empty(),
            _ => !self.api_token.is_empty(),
        };
        self.publish && has_creds && !self.zone.is_empty() && !self.domain.is_empty()
    }

    fn public(&self) -> DnsConfigPublic {
        DnsConfigPublic {
            provider: self.provider.clone(),
            configured: self.is_configured(),
            publish: self.publish,
            domain: self.domain.clone(),
            zone: self.zone.clone(),
            has_token: !self.api_token.is_empty(),
            host: self.host.clone(),
            service: self.service.clone(),
            proto: self.proto.clone(),
            ttl: self.ttl,
            priority: self.priority,
            weight: self.weight,
        }
    }
}

fn load_settings_map(store: &ServerStore) -> Result<HashMap<String, String>, ApiError> {
    let conn = store.db.lock().unwrap();
    let mut stmt = conn.prepare("SELECT key, COALESCE(value, '') FROM settings")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut map = HashMap::new();
    for row in rows {
        let (k, v) = row?;
        map.insert(k, v);
    }
    Ok(map)
}

fn provider_keys(provider: &str) -> (&'static str, &'static str, &'static str, &'static str) {
    match provider {
        "porkbun" => (
            "dns_porkbun_api_token",
            "dns_porkbun_api_secret",
            "",
            "dns_porkbun_zone",
        ),
        "digitalocean" => (
            "dns_digitalocean_api_token",
            "",
            "",
            "dns_digitalocean_zone",
        ),
        "route53" => (
            "dns_route53_api_token",
            "dns_route53_api_secret",
            "dns_route53_session_token",
            "dns_route53_zone",
        ),
        _ => ("dns_api_token", "", "", "dns_zone"),
    }
}

fn load_dns_config(
    store: &ServerStore,
    provider_override: Option<&str>,
) -> Result<DnsRuntimeConfig, ApiError> {
    let s = load_settings_map(store)?;
    let raw_provider = provider_override
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| {
            s.get("dns_provider")
                .map(String::as_str)
                .filter(|v| !v.trim().is_empty())
        })
        .unwrap_or("cloudflare")
        .to_ascii_lowercase();
    let provider = match raw_provider.as_str() {
        "cloudflare" | "porkbun" | "digitalocean" | "route53" => raw_provider,
        _ => "cloudflare".to_string(),
    };
    let (tok_k, sec_k, ses_k, zone_k) = provider_keys(&provider);

    let domain = s
        .get("dns_domain")
        .map(|v| v.trim().trim_end_matches('.').to_string())
        .unwrap_or_default();
    let mut zone = s
        .get(zone_k)
        .map(|v| v.trim().to_string())
        .unwrap_or_default();
    if zone.is_empty() && matches!(provider.as_str(), "porkbun" | "digitalocean") {
        zone = domain.clone();
    }

    let api_token = s
        .get(tok_k)
        .map(|v| v.trim().to_string())
        .unwrap_or_default();
    let api_secret = if sec_k.is_empty() {
        String::new()
    } else {
        s.get(sec_k)
            .map(|v| v.trim().to_string())
            .unwrap_or_default()
    };
    let session_token = if ses_k.is_empty() {
        String::new()
    } else {
        s.get(ses_k)
            .map(|v| v.trim().to_string())
            .unwrap_or_default()
    };

    let publish = s
        .get("dns_publish")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
    let host = s
        .get("dns_host")
        .map(|v| v.trim().trim_end_matches('.').to_string())
        .unwrap_or_default();
    let service = s
        .get("dns_service")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "_minecraft".to_string());
    let proto = s
        .get("dns_proto")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "_tcp".to_string());
    let ttl = s
        .get("dns_ttl")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(120);
    let priority = s
        .get("dns_priority")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|v| *v >= 0)
        .unwrap_or(0);
    let weight = s
        .get("dns_weight")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|v| *v >= 0)
        .unwrap_or(5);

    Ok(DnsRuntimeConfig {
        provider,
        publish,
        domain,
        zone,
        api_token,
        api_secret,
        session_token,
        host,
        service,
        proto,
        ttl,
        priority,
        weight,
    })
}

fn list_dns_records(store: &ServerStore) -> Result<Vec<DnsRecord>, ApiError> {
    let conn = store.db.lock().unwrap();
    let mut stmt = conn.prepare(
        "SELECT COALESCE(provider,'cloudflare'), server_id, COALESCE(record_id,''), name,
                COALESCE(subdomain,''), target, port, priority, weight, ttl, COALESCE(zone,''), updated_at
         FROM dns_records ORDER BY updated_at DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(DnsRecord {
            provider: r.get(0)?,
            server_id: r.get(1)?,
            record_id: r.get(2)?,
            name: r.get(3)?,
            subdomain: r.get(4)?,
            target: r.get(5)?,
            port: r.get(6)?,
            priority: r.get(7)?,
            weight: r.get(8)?,
            ttl: r.get(9)?,
            zone: r.get(10)?,
            updated_at: r.get(11)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn get_dns_record(store: &ServerStore, server_id: &str) -> Result<Option<DnsRecord>, ApiError> {
    let conn = store.db.lock().unwrap();
    conn.query_row(
        "SELECT COALESCE(provider,'cloudflare'), server_id, COALESCE(record_id,''), name,
                COALESCE(subdomain,''), target, port, priority, weight, ttl, COALESCE(zone,''), updated_at
         FROM dns_records WHERE server_id = ?1",
        params![server_id],
        |r| {
            Ok(DnsRecord {
                provider: r.get(0)?,
                server_id: r.get(1)?,
                record_id: r.get(2)?,
                name: r.get(3)?,
                subdomain: r.get(4)?,
                target: r.get(5)?,
                port: r.get(6)?,
                priority: r.get(7)?,
                weight: r.get(8)?,
                ttl: r.get(9)?,
                zone: r.get(10)?,
                updated_at: r.get(11)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

fn get_dns_subdomain(store: &ServerStore, server_id: &str) -> Result<String, ApiError> {
    let conn = store.db.lock().unwrap();
    let sub: Option<String> = conn
        .query_row(
            "SELECT subdomain FROM server_dns_preferences WHERE server_id = ?1",
            params![server_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(sub.unwrap_or_default())
}

fn ensure_underscore(s: &str) -> String {
    let t = s.trim();
    if t.starts_with('_') {
        t.to_string()
    } else {
        format!("_{t}")
    }
}

fn build_srv_names(
    service: &str,
    proto: &str,
    subdomain: &str,
    domain: &str,
) -> (String, String, String) {
    let svc = ensure_underscore(service);
    let prt = ensure_underscore(proto);
    let clean_domain = domain.trim().trim_end_matches('.');
    let clean_sub = subdomain.trim().trim_matches('.');
    if clean_sub.is_empty() || clean_sub == "@" {
        (
            format!("{svc}.{prt}.{clean_domain}"),
            clean_domain.to_string(),
            "@".to_string(),
        )
    } else {
        (
            format!("{svc}.{prt}.{clean_sub}.{clean_domain}"),
            format!("{clean_sub}.{clean_domain}"),
            clean_sub.to_string(),
        )
    }
}

fn relative_name(fqdn: &str, zone: &str) -> Result<String, String> {
    let f = fqdn.trim().trim_end_matches('.').to_ascii_lowercase();
    let z = zone.trim().trim_end_matches('.').to_ascii_lowercase();
    let suffix = format!(".{z}");
    if let Some(rel) = f.strip_suffix(&suffix) {
        Ok(rel.to_string())
    } else if f == z {
        Ok("@".to_string())
    } else {
        Err(format!("record {fqdn} is not inside zone {zone}"))
    }
}

// --- Pure-Rust HMAC-SHA256 for AWS SigV4 (Route 53) ---

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    const BLOCK_SIZE: usize = 64;
    let mut k = if key.len() > BLOCK_SIZE {
        Sha256::digest(key).to_vec()
    } else {
        key.to_vec()
    };
    k.resize(BLOCK_SIZE, 0);
    let mut i_pad = vec![0x36u8; BLOCK_SIZE];
    let mut o_pad = vec![0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        i_pad[i] ^= k[i];
        o_pad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(&i_pad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(&o_pad);
    outer.update(inner_hash);
    outer.finalize().to_vec()
}

async fn route53_request(
    client: &reqwest::Client,
    cfg: &DnsRuntimeConfig,
    method: reqwest::Method,
    path: &str,
    query: &str,
    body: &[u8],
) -> Result<String, String> {
    let now = Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let region = "us-east-1";
    let service = "route53";
    let host = "route53.amazonaws.com";

    let payload_hash = hex::encode(Sha256::digest(body));
    let mut canonical_headers = format!("host:{host}\nx-amz-date:{amz_date}\n");
    let mut signed_headers = "host;x-amz-date".to_string();
    if !cfg.session_token.is_empty() {
        canonical_headers.push_str(&format!("x-amz-security-token:{}\n", cfg.session_token));
        signed_headers.push_str(";x-amz-security-token");
    }

    let canonical_uri = format!("/2013-04-01{path}");
    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        method.as_str(),
        canonical_uri,
        query,
        canonical_headers,
        signed_headers,
        payload_hash
    );
    let credential_scope = format!("{date_stamp}/{region}/{service}/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        amz_date,
        credential_scope,
        hex::encode(Sha256::digest(canonical_request.as_bytes()))
    );

    let k_date = hmac_sha256(
        format!("AWS4{}", cfg.api_secret).as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
        cfg.api_token, credential_scope, signed_headers, signature
    );

    let full_url = if query.is_empty() {
        format!("{ROUTE53_API}{path}")
    } else {
        format!("{ROUTE53_API}{path}?{query}")
    };
    let mut req = client
        .request(method, &full_url)
        .header("Host", host)
        .header("X-Amz-Date", &amz_date)
        .header("Authorization", authorization);
    if !cfg.session_token.is_empty() {
        req = req.header("X-Amz-Security-Token", &cfg.session_token);
    }
    if !body.is_empty() {
        req = req
            .header("Content-Type", "application/xml")
            .body(body.to_vec());
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("Route 53 API ({status}): {text}"));
    }
    Ok(text)
}

fn xml_tag_value(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].trim().to_string())
}

// --- Provider Operations ---

struct VerifyResult {
    zone_name: String,
    status: String,
}

async fn verify_provider(
    client: &reqwest::Client,
    cfg: &DnsRuntimeConfig,
) -> Result<VerifyResult, String> {
    match cfg.provider.as_str() {
        "cloudflare" => {
            if cfg.api_token.is_empty() || cfg.zone.is_empty() {
                return Err("Cloudflare API token and Zone ID are required".to_string());
            }
            let url = format!("{CLOUDFLARE_API}/zones/{}", urlencoding::encode(&cfg.zone));
            let resp = client
                .get(&url)
                .header("Authorization", format!("Bearer {}", cfg.api_token))
                .header("Accept", "application/json")
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = resp.status();
            let val: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| format!("decode Cloudflare response ({status}): {e}"))?;
            let ok = val.get("success").and_then(|v| v.as_bool()).unwrap_or(false);
            if !status.is_success() || !ok {
                let msg = val
                    .pointer("/errors/0/message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Cloudflare verification failed");
                return Err(format!("Cloudflare API ({status}): {msg}"));
            }
            let name = val
                .pointer("/result/name")
                .and_then(|v| v.as_str())
                .unwrap_or(&cfg.domain)
                .to_string();
            let zstatus = val
                .pointer("/result/status")
                .and_then(|v| v.as_str())
                .unwrap_or("active")
                .to_string();
            Ok(VerifyResult {
                zone_name: name,
                status: zstatus,
            })
        }
        "porkbun" => {
            if cfg.api_token.is_empty() || cfg.api_secret.is_empty() || cfg.zone.is_empty() {
                return Err("Porkbun API key, secret key, and zone domain are required".to_string());
            }
            let url = format!(
                "{PORKBUN_API}/dns/retrieve/{}",
                urlencoding::encode(&cfg.zone)
            );
            let resp = client
                .post(&url)
                .json(&serde_json::json!({
                    "apikey": cfg.api_token,
                    "secretapikey": cfg.api_secret,
                }))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = resp.status();
            let val: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| format!("decode Porkbun response ({status}): {e}"))?;
            let st = val.get("status").and_then(|v| v.as_str()).unwrap_or("");
            if !status.is_success() || st != "SUCCESS" {
                let msg = val
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Porkbun verification failed");
                return Err(format!("Porkbun API ({status}): {msg}"));
            }
            Ok(VerifyResult {
                zone_name: cfg.zone.clone(),
                status: "active".to_string(),
            })
        }
        "digitalocean" => {
            if cfg.api_token.is_empty() || cfg.zone.is_empty() {
                return Err("DigitalOcean API token and zone domain are required".to_string());
            }
            let url = format!(
                "{DIGITALOCEAN_API}/domains/{}",
                urlencoding::encode(&cfg.zone)
            );
            let resp = client
                .get(&url)
                .header("Authorization", format!("Bearer {}", cfg.api_token))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = resp.status();
            let val: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| format!("decode DigitalOcean response ({status}): {e}"))?;
            if !status.is_success() {
                let msg = val
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("DigitalOcean verification failed");
                return Err(format!("DigitalOcean API ({status}): {msg}"));
            }
            let name = val
                .pointer("/domain/name")
                .and_then(|v| v.as_str())
                .unwrap_or(&cfg.zone)
                .to_string();
            Ok(VerifyResult {
                zone_name: name,
                status: "active".to_string(),
            })
        }
        "route53" => {
            if cfg.api_token.is_empty() || cfg.api_secret.is_empty() || cfg.zone.is_empty() {
                return Err(
                    "AWS Access Key ID, Secret Access Key, and Hosted Zone ID are required"
                        .to_string(),
                );
            }
            let zone_id = cfg.zone.trim_start_matches("/hostedzone/");
            let path = format!("/hostedzone/{}", urlencoding::encode(zone_id));
            let xml =
                route53_request(client, cfg, reqwest::Method::GET, &path, "", &[]).await?;
            if xml_tag_value(&xml, "PrivateZone").as_deref() == Some("true") {
                return Err(
                    "Route 53 hosted zone is private; select a public hosted zone".to_string(),
                );
            }
            let name = xml_tag_value(&xml, "Name")
                .map(|n| n.trim_end_matches('.').to_string())
                .unwrap_or_else(|| cfg.domain.clone());
            Ok(VerifyResult {
                zone_name: name,
                status: "active".to_string(),
            })
        }
        other => Err(format!("unsupported DNS provider: {other}")),
    }
}

async fn upsert_provider_record(
    client: &reqwest::Client,
    cfg: &DnsRuntimeConfig,
    existing: Option<&DnsRecord>,
    desired: &DnsRecord,
    srv_name: &str,
) -> Result<String, String> {
    let svc = ensure_underscore(&cfg.service);
    let prt = ensure_underscore(&cfg.proto);
    match cfg.provider.as_str() {
        "cloudflare" => {
            let payload = serde_json::json!({
                "type": "SRV",
                "name": desired.name,
                "ttl": desired.ttl,
                "data": {
                    "service": svc,
                    "proto": prt,
                    "name": srv_name,
                    "priority": desired.priority,
                    "weight": desired.weight,
                    "port": desired.port,
                    "target": desired.target,
                }
            });
            let mut target_id = existing
                .filter(|r| r.provider == "cloudflare" && r.zone == cfg.zone && !r.record_id.is_empty())
                .map(|r| r.record_id.clone());

            if target_id.is_none() {
                let find_url = format!(
                    "{CLOUDFLARE_API}/zones/{}/dns_records?type=SRV&name={}",
                    urlencoding::encode(&cfg.zone),
                    urlencoding::encode(&desired.name)
                );
                if let Ok(r) = client
                    .get(&find_url)
                    .header("Authorization", format!("Bearer {}", cfg.api_token))
                    .send()
                    .await
                    && r.status().is_success()
                    && let Ok(val) = r.json::<serde_json::Value>().await
                {
                    target_id = val
                        .pointer("/result/0/id")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                }
            }

            if let Some(rec_id) = target_id {
                let url = format!(
                    "{CLOUDFLARE_API}/zones/{}/dns_records/{}",
                    urlencoding::encode(&cfg.zone),
                    urlencoding::encode(&rec_id)
                );
                let resp = client
                    .put(&url)
                    .header("Authorization", format!("Bearer {}", cfg.api_token))
                    .json(&payload)
                    .send()
                    .await
                    .map_err(|e| e.to_string())?;
                let status = resp.status();
                let val: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
                if status.is_success() && val.get("success").and_then(|v| v.as_bool()) == Some(true)
                {
                    return Ok(rec_id);
                }
                if status != reqwest::StatusCode::NOT_FOUND {
                    let msg = val
                        .pointer("/errors/0/message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Cloudflare update failed");
                    return Err(format!("Cloudflare API ({status}): {msg}"));
                }
            }

            let create_url = format!(
                "{CLOUDFLARE_API}/zones/{}/dns_records",
                urlencoding::encode(&cfg.zone)
            );
            let resp = client
                .post(&create_url)
                .header("Authorization", format!("Bearer {}", cfg.api_token))
                .json(&payload)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = resp.status();
            let val: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            if !status.is_success() || val.get("success").and_then(|v| v.as_bool()) != Some(true) {
                let msg = val
                    .pointer("/errors/0/message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Cloudflare create failed");
                return Err(format!("Cloudflare API ({status}): {msg}"));
            }
            val.pointer("/result/id")
                .and_then(|v| v.as_str())
                .map(String::from)
                .ok_or_else(|| "Cloudflare returned no record ID".to_string())
        }
        "porkbun" => {
            let rel = relative_name(&desired.name, &cfg.zone)?;
            let ttl = desired.ttl.max(600);
            let body = serde_json::json!({
                "apikey": cfg.api_token,
                "secretapikey": cfg.api_secret,
                "name": rel,
                "type": "SRV",
                "content": format!("{} {} {}", desired.weight, desired.port, desired.target),
                "ttl": ttl,
                "prio": desired.priority,
            });
            let zone_enc = urlencoding::encode(&cfg.zone);
            if let Some(ex) = existing.filter(|r| r.provider == "porkbun" && !r.record_id.is_empty())
            {
                let url = format!(
                    "{PORKBUN_API}/dns/edit/{zone_enc}/{}",
                    urlencoding::encode(&ex.record_id)
                );
                if let Ok(r) = client.post(&url).json(&body).send().await
                    && r.status().is_success()
                    && let Ok(v) = r.json::<serde_json::Value>().await
                    && v.get("status").and_then(|s| s.as_str()) == Some("SUCCESS")
                {
                    return Ok(ex.record_id.clone());
                }
            }
            let create_url = format!("{PORKBUN_API}/dns/create/{zone_enc}");
            let resp = client
                .post(&create_url)
                .json(&body)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = resp.status();
            let val: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            if !status.is_success() || val.get("status").and_then(|s| s.as_str()) != Some("SUCCESS")
            {
                let msg = val
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Porkbun create failed");
                return Err(format!("Porkbun API ({status}): {msg}"));
            }
            let id = match val.get("id") {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(serde_json::Value::Number(n)) => n.to_string(),
                _ => String::new(),
            };
            if id.is_empty() {
                return Err("Porkbun returned no record ID".to_string());
            }
            Ok(id)
        }
        "digitalocean" => {
            let rel = relative_name(&desired.name, &cfg.zone)?;
            let body = serde_json::json!({
                "type": "SRV",
                "name": rel,
                "data": desired.target,
                "port": desired.port,
                "ttl": desired.ttl.max(30),
                "priority": desired.priority,
                "weight": desired.weight,
            });
            let zone_enc = urlencoding::encode(&cfg.zone);
            if let Some(ex) =
                existing.filter(|r| r.provider == "digitalocean" && !r.record_id.is_empty())
            {
                let url = format!(
                    "{DIGITALOCEAN_API}/domains/{zone_enc}/records/{}",
                    urlencoding::encode(&ex.record_id)
                );
                if let Ok(r) = client
                    .put(&url)
                    .header("Authorization", format!("Bearer {}", cfg.api_token))
                    .json(&body)
                    .send()
                    .await
                    && r.status().is_success()
                {
                    return Ok(ex.record_id.clone());
                }
            }
            let create_url = format!("{DIGITALOCEAN_API}/domains/{zone_enc}/records");
            let resp = client
                .post(&create_url)
                .header("Authorization", format!("Bearer {}", cfg.api_token))
                .json(&body)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = resp.status();
            let val: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            if !status.is_success() {
                let msg = val
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("DigitalOcean create failed");
                return Err(format!("DigitalOcean API ({status}): {msg}"));
            }
            let id = val
                .pointer("/domain_record/id")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| "DigitalOcean returned no record ID".to_string())?;
            Ok(id.to_string())
        }
        "route53" => {
            let zone_id = cfg.zone.trim_start_matches("/hostedzone/");
            let path = format!("/hostedzone/{}/rrset", urlencoding::encode(zone_id));
            let target_dot = format!("{}.", desired.target.trim_end_matches('.'));
            let xml = format!(
                r#"<ChangeResourceRecordSetsRequest xmlns="https://route53.amazonaws.com/doc/2013-04-01/"><ChangeBatch><Changes><Change><Action>UPSERT</Action><ResourceRecordSet><Name>{}</Name><Type>SRV</Type><TTL>{}</TTL><ResourceRecords><ResourceRecord><Value>{} {} {} {}</Value></ResourceRecord></ResourceRecords></ResourceRecordSet></Change></Changes></ChangeBatch></ChangeResourceRecordSetsRequest>"#,
                desired.name, desired.ttl, desired.priority, desired.weight, desired.port, target_dot
            );
            route53_request(client, cfg, reqwest::Method::POST, &path, "", xml.as_bytes()).await?;
            Ok(desired.name.clone())
        }
        other => Err(format!("unsupported DNS provider: {other}")),
    }
}

async fn delete_provider_record(
    client: &reqwest::Client,
    cfg: &DnsRuntimeConfig,
    rec: &DnsRecord,
) -> Result<(), String> {
    if rec.record_id.is_empty() {
        return Ok(());
    }
    match cfg.provider.as_str() {
        "cloudflare" => {
            let zone = if !rec.zone.is_empty() {
                &rec.zone
            } else {
                &cfg.zone
            };
            let url = format!(
                "{CLOUDFLARE_API}/zones/{}/dns_records/{}",
                urlencoding::encode(zone),
                urlencoding::encode(&rec.record_id)
            );
            let resp = client
                .delete(&url)
                .header("Authorization", format!("Bearer {}", cfg.api_token))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if resp.status().is_success() || resp.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(());
            }
            Err(format!("Cloudflare delete returned HTTP {}", resp.status()))
        }
        "porkbun" => {
            let zone = if !rec.zone.is_empty() {
                &rec.zone
            } else {
                &cfg.zone
            };
            let url = format!(
                "{PORKBUN_API}/dns/delete/{}/{}",
                urlencoding::encode(zone),
                urlencoding::encode(&rec.record_id)
            );
            let _ = client
                .post(&url)
                .json(&serde_json::json!({
                    "apikey": cfg.api_token,
                    "secretapikey": cfg.api_secret,
                }))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            Ok(())
        }
        "digitalocean" => {
            let zone = if !rec.zone.is_empty() {
                &rec.zone
            } else {
                &cfg.zone
            };
            let url = format!(
                "{DIGITALOCEAN_API}/domains/{}/records/{}",
                urlencoding::encode(zone),
                urlencoding::encode(&rec.record_id)
            );
            let resp = client
                .delete(&url)
                .header("Authorization", format!("Bearer {}", cfg.api_token))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if resp.status().is_success() || resp.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(());
            }
            Err(format!("DigitalOcean delete returned HTTP {}", resp.status()))
        }
        "route53" => {
            let zone = if !rec.zone.is_empty() {
                &rec.zone
            } else {
                &cfg.zone
            };
            let zone_id = zone.trim_start_matches("/hostedzone/");
            let path = format!("/hostedzone/{}/rrset", urlencoding::encode(zone_id));
            let target_dot = format!("{}.", rec.target.trim_end_matches('.'));
            let xml = format!(
                r#"<ChangeResourceRecordSetsRequest xmlns="https://route53.amazonaws.com/doc/2013-04-01/"><ChangeBatch><Changes><Change><Action>DELETE</Action><ResourceRecordSet><Name>{}</Name><Type>SRV</Type><TTL>{}</TTL><ResourceRecords><ResourceRecord><Value>{} {} {} {}</Value></ResourceRecord></ResourceRecords></ResourceRecordSet></Change></Changes></ChangeBatch></ChangeResourceRecordSetsRequest>"#,
                rec.name, rec.ttl, rec.priority, rec.weight, rec.port, target_dot
            );
            let _ = route53_request(client, cfg, reqwest::Method::POST, &path, "", xml.as_bytes())
                .await;
            Ok(())
        }
        _ => Ok(()),
    }
}

fn default_subdomain_from_name(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    let capped = if trimmed.len() > 63 {
        trimmed[..63].trim_end_matches('-')
    } else {
        trimmed
    };
    if capped.is_empty() {
        "mc".to_string()
    } else {
        capped.to_string()
    }
}

fn save_dns_record(
    store: &ServerStore,
    desired: &DnsRecord,
    clean_sub: &str,
) -> Result<(), ApiError> {
    let conn = store.db.lock().unwrap();
    conn.execute(
        "INSERT INTO dns_records (server_id, record_id, name, target, port, priority, weight, ttl, zone, updated_at, subdomain, provider)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(server_id) DO UPDATE SET
           record_id = excluded.record_id,
           name = excluded.name,
           target = excluded.target,
           port = excluded.port,
           priority = excluded.priority,
           weight = excluded.weight,
           ttl = excluded.ttl,
           zone = excluded.zone,
           updated_at = excluded.updated_at,
           subdomain = excluded.subdomain,
           provider = excluded.provider",
        params![
            desired.server_id,
            desired.record_id,
            desired.name,
            desired.target,
            desired.port,
            desired.priority,
            desired.weight,
            desired.ttl,
            desired.zone,
            desired.updated_at,
            desired.subdomain,
            desired.provider,
        ],
    )?;
    conn.execute(
        "INSERT INTO server_dns_preferences (server_id, subdomain) VALUES (?1, ?2)
         ON CONFLICT(server_id) DO UPDATE SET subdomain = excluded.subdomain",
        params![desired.server_id, clean_sub],
    )?;
    Ok(())
}

async fn remove_server_dns_internal(store: &ServerStore, server_id: &str) -> Result<(), String> {
    let existing = get_dns_record(store, server_id).map_err(|e| e.message)?;
    let Some(rec) = existing else {
        return Ok(());
    };
    let cfg = load_dns_config(store, Some(&rec.provider)).map_err(|e| e.message)?;
    let provider_err = if !cfg.api_token.is_empty() {
        delete_provider_record(&store.http, &cfg, &rec).await.err()
    } else {
        None
    };
    {
        let conn = store.db.lock().unwrap();
        let _ = conn.execute("DELETE FROM dns_records WHERE server_id = ?1", params![server_id]);
    }
    if let Some(err) = provider_err {
        return Err(err);
    }
    Ok(())
}

/// Automatically publish or update a server's DNS SRV record with the configured
/// DNS provider (e.g. Cloudflare) whenever DNS publishing is enabled.
/// If `host_port == 0`, any existing SRV record for the server is removed.
pub async fn sync_server_dns(
    store: &ServerStore,
    server_id: &str,
) -> Result<Option<DnsRecord>, String> {
    let cfg = load_dns_config(store, None).map_err(|e| e.message)?;
    if !cfg.is_configured() {
        return Ok(None);
    }
    let srv = store.get(server_id).map_err(|e| e.message)?;
    if srv.host_port == 0 {
        remove_server_dns_internal(store, server_id).await?;
        return Ok(None);
    }

    let existing = get_dns_record(store, server_id).map_err(|e| e.message)?;
    let pref_sub = get_dns_subdomain(store, server_id).unwrap_or_default();
    let sub_input = if !pref_sub.trim().is_empty() {
        pref_sub
    } else if let Some(ref ex) = existing
        && !ex.subdomain.trim().is_empty()
    {
        ex.subdomain.clone()
    } else {
        default_subdomain_from_name(&srv.name)
    };

    let (record_name, srv_name, clean_sub) =
        build_srv_names(&cfg.service, &cfg.proto, &sub_input, &cfg.domain);
    let target = existing
        .as_ref()
        .map(|r| r.target.trim().trim_end_matches('.').to_string())
        .filter(|t| !t.is_empty())
        .or_else(|| (!cfg.host.is_empty()).then(|| cfg.host.clone()))
        .unwrap_or_else(|| cfg.domain.clone());
    let priority = existing
        .as_ref()
        .map(|r| r.priority)
        .unwrap_or(cfg.priority)
        .max(0);
    let weight = existing
        .as_ref()
        .map(|r| r.weight)
        .unwrap_or(cfg.weight)
        .max(0);
    let now = Utc::now().to_rfc3339();

    let mut desired = DnsRecord {
        provider: cfg.provider.clone(),
        server_id: srv.id.clone(),
        record_id: String::new(),
        name: record_name,
        subdomain: clean_sub.clone(),
        target,
        port: i64::from(srv.host_port),
        priority,
        weight,
        ttl: cfg.ttl,
        zone: cfg.zone.clone(),
        updated_at: now,
    };

    let record_id =
        upsert_provider_record(&store.http, &cfg, existing.as_ref(), &desired, &srv_name).await?;
    desired.record_id = record_id;
    save_dns_record(store, &desired, &clean_sub).map_err(|e| e.message)?;
    eprintln!(
        "[dns] synced {} SRV {} -> {}:{} (id={})",
        desired.provider, desired.name, desired.target, desired.port, desired.record_id
    );
    Ok(Some(desired))
}

pub async fn remove_server_dns_quiet(store: &ServerStore, server_id: &str) {
    if let Err(err) = remove_server_dns_internal(store, server_id).await {
        eprintln!("[dns] remove failed for server {server_id}: {err}");
    }
}

// --- HTTP Handlers ---

pub async fn handle_list_dns(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("settings.manage") && !user.has_permission("dns.read") {
        return Err(ApiError::forbidden("missing permission"));
    }
    let records = list_dns_records(&store)?;
    let cfg = load_dns_config(&store, None)?;
    let pub_cfg = cfg.public();
    Ok(Json(serde_json::json!({
        "records": records,
        "config": pub_cfg,
        "configured": cfg.is_configured(),
    })))
}

#[derive(Debug, Default, Deserialize)]
pub struct TestDnsReq {
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub api_token: Option<String>,
    #[serde(default)]
    pub api_secret: Option<String>,
    #[serde(default)]
    pub session_token: Option<String>,
    #[serde(default)]
    pub zone: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
}

pub async fn handle_test_dns(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    body: Option<Json<TestDnsReq>>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("settings.manage") {
        return Err(ApiError::forbidden("missing permission settings.manage"));
    }
    let req = body.map(|b| b.0).unwrap_or_default();
    let mut cfg = load_dns_config(&store, req.provider.as_deref())?;
    if let Some(tok) = req.api_token.filter(|v| !v.trim().is_empty()) {
        cfg.api_token = tok.trim().to_string();
    }
    if let Some(sec) = req.api_secret.filter(|v| !v.trim().is_empty()) {
        cfg.api_secret = sec.trim().to_string();
    }
    if let Some(ses) = req.session_token.filter(|v| !v.trim().is_empty()) {
        cfg.session_token = ses.trim().to_string();
    }
    if let Some(dom) = req.domain.filter(|v| !v.trim().is_empty()) {
        cfg.domain = dom.trim().trim_end_matches('.').to_string();
    }
    if let Some(zone) = req.zone.filter(|v| !v.trim().is_empty()) {
        cfg.zone = zone.trim().to_string();
    } else if cfg.zone.is_empty() && matches!(cfg.provider.as_str(), "porkbun" | "digitalocean") {
        cfg.zone = cfg.domain.clone();
    }

    match verify_provider(&store.http, &cfg).await {
        Ok(res) => Ok(Json(serde_json::json!({
            "ok": true,
            "zone_name": res.zone_name,
            "status": res.status,
            "message": format!("Successfully verified zone \"{}\" (status: {})", res.zone_name, res.status),
        }))),
        Err(msg) => Ok(Json(serde_json::json!({
            "ok": false,
            "message": msg,
        }))),
    }
}

pub async fn handle_get_server_dns(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "dns.read")?;
    let srv = store.get(&id)?;
    let cfg = load_dns_config(&store, None)?;
    let record = get_dns_record(&store, &id)?;
    let mut subdomain = get_dns_subdomain(&store, &id)?;
    if subdomain.is_empty()
        && let Some(ref rec) = record
    {
        subdomain = rec.subdomain.clone();
    }
    let join_address = record
        .as_ref()
        .map(DnsRecord::join_address)
        .unwrap_or_default();

    Ok(Json(serde_json::json!({
        "record": record,
        "subdomain": subdomain,
        "provider": cfg.provider,
        "configured": cfg.is_configured(),
        "domain": cfg.domain,
        "server_id": srv.id,
        "server_name": srv.name,
        "host_port": srv.host_port,
        "join_address": join_address,
    })))
}

#[derive(Debug, Default, Deserialize)]
pub struct PublishDnsReq {
    #[serde(default)]
    pub subdomain: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub port: Option<i64>,
    #[serde(default)]
    pub priority: Option<i64>,
    #[serde(default)]
    pub weight: Option<i64>,
}

pub async fn handle_publish_server_dns(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    body: Option<Json<PublishDnsReq>>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "dns.manage")?;
    let srv = store.get(&id)?;
    let cfg = load_dns_config(&store, None)?;
    if !cfg.is_configured() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "not_configured",
            "DNS publishing is not configured or disabled",
        ));
    }
    let req = body.map(|b| b.0).unwrap_or_default();
    let port = req
        .port
        .filter(|p| *p > 0)
        .unwrap_or(i64::from(srv.host_port));
    if port <= 0 {
        return Err(ApiError::bad_request("a valid server port is required"));
    }

    let existing = get_dns_record(&store, &id)?;
    let sub_input = req
        .subdomain
        .unwrap_or_else(|| get_dns_subdomain(&store, &id).unwrap_or_default());
    let (record_name, srv_name, clean_sub) =
        build_srv_names(&cfg.service, &cfg.proto, &sub_input, &cfg.domain);
    let target = req
        .target
        .map(|t| t.trim().trim_end_matches('.').to_string())
        .filter(|t| !t.is_empty())
        .or_else(|| (!cfg.host.is_empty()).then(|| cfg.host.clone()))
        .unwrap_or_else(|| cfg.domain.clone());
    let priority = req.priority.unwrap_or(cfg.priority).max(0);
    let weight = req.weight.unwrap_or(cfg.weight).max(0);
    let now = Utc::now().to_rfc3339();

    let mut desired = DnsRecord {
        provider: cfg.provider.clone(),
        server_id: srv.id.clone(),
        record_id: String::new(),
        name: record_name,
        subdomain: clean_sub.clone(),
        target,
        port,
        priority,
        weight,
        ttl: cfg.ttl,
        zone: cfg.zone.clone(),
        updated_at: now.clone(),
    };

    let record_id =
        upsert_provider_record(&store.http, &cfg, existing.as_ref(), &desired, &srv_name)
            .await
            .map_err(|e| ApiError::internal(format!("publish DNS record: {e}")))?;
    desired.record_id = record_id;
    save_dns_record(&store, &desired, &clean_sub)?;

    let join_address = desired.join_address();
    Ok(Json(serde_json::json!({
        "ok": true,
        "record": desired,
        "join_address": join_address,
    })))
}

pub async fn handle_remove_server_dns(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "dns.manage")?;
    if let Some(rec) = get_dns_record(&store, &id)? {
        let cfg = load_dns_config(&store, Some(&rec.provider))?;
        if !cfg.api_token.is_empty() {
            delete_provider_record(&store.http, &cfg, &rec)
                .await
                .map_err(|e| ApiError::internal(format!("remove DNS record: {e}")))?;
        }
        let conn = store.db.lock().unwrap();
        conn.execute("DELETE FROM dns_records WHERE server_id = ?1", params![id])?;
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}
