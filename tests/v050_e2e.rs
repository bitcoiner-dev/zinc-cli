use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bitcoin::hashes::{sha256, Hash};
use bitcoin::psbt::Psbt;
use bitcoin::{Address, Amount, Network, OutPoint, ScriptBuf, Transaction, TxIn, TxOut, Txid};
use fs2::FileExt;
use httpmock::prelude::*;
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};
use zinc_core::vault::derive_argon2id_key;

const BIN: &str = env!("CARGO_BIN_EXE_zinc-cli");
const TEST_MNEMONIC: &str =
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

fn unique_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "zinc-cli-v050-{prefix}-{}-{nanos}",
        std::process::id()
    ))
}

fn clean_cmd(home: &Path) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.env("HOME", home);
    for key in [
        "ZINC_CLI_PROFILE",
        "ZINC_CLI_DATA_DIR",
        "ZINC_CLI_PASSWORD_ENV",
        "ZINC_CLI_VAULT_KEY_ENV",
        "ZINC_CLI_VAULT_KEY_FILE",
        "ZINC_CLI_OUTPUT",
        "ZINC_CLI_JSON",
        "ZINC_CLI_NETWORK",
        "ZINC_CLI_SCHEME",
        "ZINC_CLI_PAYMENT_ADDRESS_TYPE",
        "ZINC_PAYMENT_ADDRESS_TYPE",
        "ZINC_CLI_ESPLORA_URL",
        "ZINC_CLI_ORD_URL",
        "ZINC_CLI_CORRELATION_ID",
        "ZINC_CLI_LOG_JSON",
        "ZINC_CLI_IDEMPOTENCY_KEY",
        "ZINC_CLI_NETWORK_TIMEOUT_SECS",
        "ZINC_CLI_NETWORK_RETRIES",
        "ZINC_CLI_POLICY_MODE",
        "ZINC_WALLET_PASSWORD",
        "ZINC_WALLET_KEY",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

fn parse_json(bytes: &[u8]) -> Value {
    let s = String::from_utf8_lossy(bytes);
    for line in s.lines().rev() {
        let trimmed = line.trim();
        if trimmed.starts_with('{') {
            if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                return v;
            }
        }
    }
    panic!("No JSON envelope found in output: {s}");
}

fn assert_err_envelope(
    output: &std::process::Output,
    expected_exit: i32,
    expected_type: &str,
    expected_code: &str,
    expected_retryable: bool,
) -> Value {
    let json = parse_json(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(expected_exit),
        "unexpected exit code; envelope={json}, stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(json["ok"], false, "expected ok=false; json={json}");
    assert_eq!(json["error"]["exit_code"], expected_exit);
    assert_eq!(json["error"]["type"], expected_type);
    assert_eq!(json["error"]["code"], expected_code);
    assert_eq!(json["error"]["retryable"], expected_retryable);
    json
}

fn scripthash_hex(script: &ScriptBuf) -> String {
    sha256::Hash::hash(script.as_bytes()).to_string()
}

fn make_funding_tx(payment_addr: &str, taproot_addr: &str) -> Transaction {
    let pay_spk = Address::from_str(payment_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();
    let tap_spk = Address::from_str(taproot_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();

    Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x11; 32]), 0),
            ..Default::default()
        }],
        output: vec![
            // vout 0: clean cardinal payment UTXO (100,000 sats)
            TxOut {
                value: Amount::from_sat(100_000),
                script_pubkey: pay_spk,
            },
            // vout 1: inscribed taproot UTXO (546 sats)
            TxOut {
                value: Amount::from_sat(546),
                script_pubkey: tap_spk,
            },
        ],
    }
}

fn esplora_tx_json(
    tx: &Transaction,
    block_height: u32,
    block_hash: &str,
    block_time: u64,
) -> Value {
    let txid = tx.compute_txid().to_string();
    let prev_txid = tx.input[0].previous_output.txid.to_string();
    let vin = vec![json!({
        "txid": prev_txid,
        "vout": tx.input[0].previous_output.vout,
        "prevout": {
            "scriptpubkey": "00140000000000000000000000000000000000000000",
            "scriptpubkey_asm": "",
            "scriptpubkey_type": "v0_p2wpkh",
            "value": 101_000
        },
        "scriptsig": "",
        "scriptsig_asm": "",
        "witness": [],
        "is_coinbase": false,
        "sequence": tx.input[0].sequence.to_consensus_u32()
    })];
    let vout: Vec<Value> = tx
        .output
        .iter()
        .map(|o| {
            let spk_hex = hex::encode(o.script_pubkey.as_bytes());
            json!({
                "scriptpubkey": spk_hex,
                "scriptpubkey_asm": "",
                "scriptpubkey_type": if o.script_pubkey.is_p2tr() { "v1_p2tr" } else { "v0_p2wpkh" },
                "value": o.value.to_sat()
            })
        })
        .collect();

    json!({
        "txid": txid,
        "version": tx.version.0,
        "locktime": tx.lock_time.to_consensus_u32(),
        "vin": vin,
        "vout": vout,
        "size": bitcoin::consensus::encode::serialize(tx).len(),
        "weight": tx.weight().to_wu(),
        "fee": 454,
        "status": {
            "confirmed": true,
            "block_height": block_height,
            "block_hash": block_hash,
            "block_time": block_time
        }
    })
}

struct FundedMockBackends {
    esplora: MockServer,
    ord: MockServer,
    funding_tx: Transaction,
    funding_txid: String,
    inscription_id: String,
    block_height: u32,
}

impl FundedMockBackends {
    fn start(payment_addr: &str, taproot_addr: &str) -> Self {
        let esplora = MockServer::start();
        let ord = MockServer::start();

        let funding_tx = make_funding_tx(payment_addr, taproot_addr);
        let funding_txid = funding_tx.compute_txid().to_string();
        let inscription_id = format!("{funding_txid}i0");

        let genesis_hash = "0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206";
        let block_height: u32 = 1;
        let block_hash = "0000000000000000000000000000000000000000000000000000000000000001";
        let block_time: u64 = 1_700_000_200;

        let pay_spk = funding_tx.output[0].script_pubkey.clone();
        let tap_spk = funding_tx.output[1].script_pubkey.clone();
        let pay_sh = scripthash_hex(&pay_spk);
        let tap_sh = scripthash_hex(&tap_spk);

        let tx_json = esplora_tx_json(&funding_tx, block_height, block_hash, block_time);
        let tx_json_str = tx_json.to_string();

        esplora.mock(|when, then| {
            when.method(GET).path("/blocks/tip/hash");
            then.status(200).body(block_hash);
        });
        esplora.mock(|when, then| {
            when.method(GET).path("/blocks/tip/height");
            then.status(200).body(block_height.to_string());
        });
        esplora.mock(|when, then| {
            when.method(GET).path("/block-height/0");
            then.status(200).body(genesis_hash);
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path(format!("/block-height/{block_height}"));
            then.status(200).body(block_hash);
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/block/{block_hash}/status"));
            then.status(200)
                .header("content-type", "application/json")
                .body(format!(
                    r#"{{"in_best_chain":true,"height":{block_height},"next_best":null}}"#
                ));
        });
        let blocks_body = json!([{
            "id": block_hash,
            "height": block_height,
            "version": 1,
            "timestamp": block_time,
            "tx_count": 1,
            "size": 200,
            "weight": 800,
            "merkle_root": "0000000000000000000000000000000000000000000000000000000000000000",
            "previousblockhash": genesis_hash,
            "mediantime": block_time,
            "nonce": 0,
            "bits": 0,
            "difficulty": 1
        }])
        .to_string();
        let blocks_body_clone = blocks_body.clone();
        esplora.mock(|when, then| {
            when.method(GET).path("/blocks");
            then.status(200)
                .header("content-type", "application/json")
                .body(blocks_body);
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/blocks/{block_height}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(blocks_body_clone);
        });

        // Funded payment scripthash
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/scripthash/{pay_sh}/utxo"));
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!([{
                        "txid": funding_txid,
                        "vout": 0,
                        "status": {
                            "confirmed": true,
                            "block_height": block_height,
                            "block_hash": block_hash,
                            "block_time": block_time
                        },
                        "value": 100_000
                    }])
                    .to_string(),
                );
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path(format!("/scripthash/{pay_sh}/txs/mempool"));
            then.status(200)
                .header("content-type", "application/json")
                .body("[]");
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path(format!("/scripthash/{pay_sh}/txs/chain"));
            then.status(200)
                .header("content-type", "application/json")
                .body(json!([tx_json]).to_string());
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/scripthash/{pay_sh}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"{"chain_stats":{"tx_count":1,"funded_txo_count":1,"funded_txo_sum":100000,"spent_txo_count":0,"spent_txo_sum":0},"mempool_stats":{"tx_count":0,"funded_txo_count":0,"funded_txo_sum":0,"spent_txo_count":0,"spent_txo_sum":0}}"#);
        });

        // Funded taproot scripthash (inscribed UTXO)
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/scripthash/{tap_sh}/utxo"));
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!([{
                        "txid": funding_txid,
                        "vout": 1,
                        "status": {
                            "confirmed": true,
                            "block_height": block_height,
                            "block_hash": block_hash,
                            "block_time": block_time
                        },
                        "value": 546
                    }])
                    .to_string(),
                );
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path(format!("/scripthash/{tap_sh}/txs/mempool"));
            then.status(200)
                .header("content-type", "application/json")
                .body("[]");
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path(format!("/scripthash/{tap_sh}/txs/chain"));
            then.status(200)
                .header("content-type", "application/json")
                .body(json!([tx_json]).to_string());
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/scripthash/{tap_sh}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"{"chain_stats":{"tx_count":1,"funded_txo_count":1,"funded_txo_sum":546,"spent_txo_count":0,"spent_txo_sum":0},"mempool_stats":{"tx_count":0,"funded_txo_count":0,"funded_txo_sum":0,"spent_txo_count":0,"spent_txo_sum":0}}"#);
        });

        // Fallback empty scripthashes
        esplora.mock(|when, then| {
            when.method(GET)
                .path_matches(httpmock::Regex::new(r"^/scripthash/[^/]+/utxo$").unwrap());
            then.status(200)
                .header("content-type", "application/json")
                .body("[]");
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path_matches(httpmock::Regex::new(r"^/scripthash/[^/]+/txs").unwrap());
            then.status(200)
                .header("content-type", "application/json")
                .body("[]");
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path_matches(httpmock::Regex::new(r"^/scripthash/[^/]+$").unwrap());
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"{"chain_stats":{"tx_count":0,"funded_txo_count":0,"funded_txo_sum":0,"spent_txo_count":0,"spent_txo_sum":0},"mempool_stats":{"tx_count":0,"funded_txo_count":0,"funded_txo_sum":0,"spent_txo_count":0,"spent_txo_sum":0}}"#);
        });

        // Transaction lookups & outspends
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{funding_txid}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(tx_json_str);
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{funding_txid}/status"));
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!({
                        "confirmed": true,
                        "block_height": block_height,
                        "block_hash": block_hash,
                        "block_time": block_time
                    })
                    .to_string(),
                );
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path(format!("/tx/{funding_txid}/outspends"));
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"[{"spent":false},{"spent":false}]"#);
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path_matches(httpmock::Regex::new(r"^/tx/[^/]+/outspend/\d+$").unwrap());
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"{"spent":false}"#);
        });
        esplora.mock(|when, then| {
            when.method(GET).path("/txs/outspends");
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"[[{"spent":false},{"spent":false}]]"#);
        });

        // Ord endpoints: blockheight, blockhash, POST /outputs, GET /inscription/<id>
        ord.mock(|when, then| {
            when.method(GET).path("/blockheight");
            then.status(200).body(block_height.to_string());
        });
        ord.mock(|when, then| {
            when.method(GET).path(format!("/blockhash/{block_height}"));
            then.status(200).body(block_hash);
        });
        let pay_addr_str = payment_addr.to_string();
        let tap_addr_str = taproot_addr.to_string();
        ord.mock(|when, then| {
            when.method(POST).path("/outputs");
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!([
                        {
                            "indexed": true,
                            "address": pay_addr_str,
                            "outpoint": format!("{funding_txid}:0"),
                            "transaction": funding_txid,
                            "value": 100_000,
                            "sat_ranges": [[5_000_000_001_u64, 5_000_100_001_u64]],
                            "inscriptions": [],
                            "spent": false,
                            "runes": {}
                        },
                        {
                            "indexed": true,
                            "address": tap_addr_str,
                            "outpoint": format!("{funding_txid}:1"),
                            "transaction": funding_txid,
                            "value": 546,
                            "sat_ranges": [[5_000_200_001_u64, 5_000_200_547_u64]],
                            "inscriptions": [inscription_id],
                            "spent": false,
                            "runes": {}
                        }
                    ])
                    .to_string(),
                );
        });
        ord.mock(|when, then| {
            when.method(GET)
                .path(format!("/inscription/{inscription_id}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!({
                        "id": inscription_id,
                        "number": 42,
                        "satpoint": format!("{funding_txid}:1:0"),
                        "value": 546,
                        "content_type": "text/plain;charset=utf-8"
                    })
                    .to_string(),
                );
        });

        Self {
            esplora,
            ord,
            funding_tx,
            funding_txid,
            inscription_id,
            block_height,
        }
    }
}

// ---------------------------------------------------------------------------
// 1. Security & P0 regressions
// ---------------------------------------------------------------------------

#[test]
fn path_traversal_rejected_on_profile_and_snapshot_name_with_exit_2() {
    let home = unique_dir("traversal-home");
    let data_dir = unique_dir("traversal-data");
    fs::create_dir_all(&home).unwrap();

    // --profile ../evil
    let bad_profile = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "pw")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--profile",
            "../evil",
            "wallet",
            "info",
        ])
        .output()
        .unwrap();
    assert_err_envelope(&bad_profile, 2, "invalid", "invalid_input", false);

    // Initialize valid wallet then test snapshot save --name ../evil
    let init = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "pw")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "wallet",
            "init",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(init.status.code(), Some(0));

    let bad_snap = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "pw")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "snapshot",
            "save",
            "--name",
            "../evil",
        ])
        .output()
        .unwrap();
    assert_err_envelope(&bad_snap, 2, "invalid", "invalid_input", false);

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[cfg(unix)]
#[test]
fn unix_permissions_enforced_0700_dirs_and_0600_secret_files() {
    use std::os::unix::fs::PermissionsExt;

    let home = unique_dir("perms-home");
    let data_dir = unique_dir("perms-data");
    fs::create_dir_all(&home).unwrap();

    let init = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "pw")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "wallet",
            "init",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(init.status.code(), Some(0));

    let profiles_dir = data_dir.join("profiles");
    let profile_file = profiles_dir.join("default.json");
    let ordkey_file = profiles_dir.join("default.ordkey");
    let lock_file = profiles_dir.join("default.lock");

    assert_eq!(
        fs::metadata(&profiles_dir).unwrap().permissions().mode() & 0o777,
        0o700,
        "profiles dir must be 0700"
    );
    for (label, path) in [
        ("profile json", &profile_file),
        ("ordkey", &ordkey_file),
        ("lock file", &lock_file),
    ] {
        assert!(path.exists(), "{label} should exist at {}", path.display());
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600,
            "{label} must have 0600 permissions"
        );
    }

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn idempotency_cache_redacts_revealed_mnemonic_and_uses_sha256_fingerprint() {
    let home = unique_dir("idem-redact-home");
    let data_dir = unique_dir("idem-redact-data");
    fs::create_dir_all(&home).unwrap();

    let out = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "pw")
        .args([
            "--agent",
            "--reveal",
            "--idempotency-key",
            "init-reveal-key-1",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "wallet",
            "init",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let json = parse_json(&out.stdout);
    let revealed_phrase = json["phrase"].as_str().expect("revealed phrase");
    assert!(!revealed_phrase.starts_with('<'));

    let idem_file = data_dir.join("idempotency").join("default.json");
    assert!(idem_file.exists(), "idempotency store should exist");
    let raw = fs::read_to_string(&idem_file).unwrap();
    assert!(
        !raw.contains(revealed_phrase),
        "idempotency store on disk must NEVER contain plaintext mnemonic"
    );
    let parsed: Value = serde_json::from_str(&raw).unwrap();
    let entry = &parsed["entries"]["init-reveal-key-1"];
    assert_eq!(
        entry["value"]["phrase"],
        "<redacted from idempotency cache>"
    );
    assert!(entry["value"].get("words").is_none());

    // Fingerprint must be a 64-character lowercase hex SHA-256 digest.
    let fp = entry["fingerprint"].as_str().expect("fingerprint");
    assert_eq!(fp.len(), 64, "SHA-256 fingerprint must be 64 hex chars");
    assert!(fp.chars().all(|c| c.is_ascii_hexdigit()));

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn precedence_defaults_custom_urls_and_transient_overrides() {
    let home = unique_dir("prec-home");
    let data_dir = unique_dir("prec-data");
    fs::create_dir_all(&home).unwrap();

    // 1. Default network is bitcoin with zincwallet.app URLs
    let default_init = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "pw")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--profile",
            "mainnet_default",
            "wallet",
            "init",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(default_init.status.code(), Some(0));
    let def_json = parse_json(&default_init.stdout);
    assert_eq!(def_json["network"], "bitcoin");
    assert_eq!(def_json["esplora_url"], "https://esplora.zincwallet.app");
    assert_eq!(def_json["ord_url"], "https://ord.zincwallet.app");

    // 2. Explicit CLI flags beat ZINC_CLI_* env vars on wallet init and persist to profile
    let custom_init = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "pw")
        .env("ZINC_CLI_ESPLORA_URL", "https://env-esplora.example")
        .env("ZINC_CLI_ORD_URL", "https://env-ord.example")
        .env("ZINC_CLI_PROFILE", "env_ignored")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--profile",
            "custom_urls",
            "--esplora-url",
            "https://cli-esplora.example",
            "--ord-url",
            "https://cli-ord.example",
            "wallet",
            "init",
            "--network",
            "signet",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(custom_init.status.code(), Some(0));
    let custom_json = parse_json(&custom_init.stdout);
    assert_eq!(custom_json["profile"], "custom_urls");
    assert_eq!(custom_json["esplora_url"], "https://cli-esplora.example");
    assert_eq!(custom_json["ord_url"], "https://cli-ord.example");

    // 3. Transient runtime --esplora-url / --ord-url override does NOT overwrite persisted Profile
    let transient_info = clean_cmd(&home)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--profile",
            "custom_urls",
            "--esplora-url",
            "https://transient-esplora.example",
            "--ord-url",
            "https://transient-ord.example",
            "wallet",
            "info",
        ])
        .output()
        .unwrap();
    assert_eq!(transient_info.status.code(), Some(0));
    let tr_json = parse_json(&transient_info.stdout);
    assert_eq!(tr_json["esplora_url"], "https://transient-esplora.example");
    assert_eq!(tr_json["ord_url"], "https://transient-ord.example");

    let persisted_raw: Value = serde_json::from_str(
        &fs::read_to_string(data_dir.join("profiles/custom_urls.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(persisted_raw["esplora_url"], "https://cli-esplora.example");
    assert_eq!(persisted_raw["ord_url"], "https://cli-ord.example");

    // 4. Conflicting --network on existing profile returns profile_network_mismatch (exit 10)
    let mismatch = clean_cmd(&home)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--profile",
            "custom_urls",
            "--network",
            "bitcoin",
            "wallet",
            "info",
        ])
        .output()
        .unwrap();
    assert_err_envelope(&mismatch, 10, "config", "profile_network_mismatch", false);

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn profile_lock_rejects_concurrent_lock_and_recovers_on_drop() {
    let home = unique_dir("lock-home");
    let data_dir = unique_dir("lock-data");
    fs::create_dir_all(&home).unwrap();
    let profiles_dir = data_dir.join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    let lock_path = profiles_dir.join("default.lock");

    let mut held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&lock_path)
        .unwrap();
    held.try_lock_exclusive().unwrap();
    held.write_all(br#"{"pid":7777,"created_at_unix":1700000000}"#)
        .unwrap();
    held.flush().unwrap();

    let blocked = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "pw")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "wallet",
            "init",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_err_envelope(&blocked, 10, "config", "profile_locked", true);

    FileExt::unlock(&held).unwrap();
    drop(held);

    let recovered = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "pw")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "wallet",
            "init",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(recovered.status.code(), Some(0));

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

// ---------------------------------------------------------------------------
// 2. Vault v3 + Passphrase + Migration
// ---------------------------------------------------------------------------

#[test]
fn vault_v3_unlock_modes_password_kek_key_env_and_key_file() {
    let home = unique_dir("v3-modes-home");
    let data_dir = unique_dir("v3-modes-data");
    fs::create_dir_all(&home).unwrap();

    // A. password_kek
    let init_pw = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "pw-secret")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--profile",
            "pw_mode",
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "signet",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(init_pw.status.code(), Some(0));
    assert_eq!(parse_json(&init_pw.stdout)["vault_mode"], "password_kek");

    let reveal_pw = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "pw-secret")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--profile",
            "pw_mode",
            "wallet",
            "reveal-mnemonic",
        ])
        .output()
        .unwrap();
    assert_eq!(reveal_pw.status.code(), Some(0));
    assert_eq!(parse_json(&reveal_pw.stdout)["phrase"], TEST_MNEMONIC);

    // B. key_env (fast headless 256-bit hex DEK without Argon2 password)
    let dek_hex = "a1".repeat(32);
    let init_env = clean_cmd(&home)
        .env("MY_AGENT_DEK", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--profile",
            "env_mode",
            "--vault-key-env",
            "MY_AGENT_DEK",
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "signet",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(init_env.status.code(), Some(0));
    assert_eq!(parse_json(&init_env.stdout)["vault_mode"], "key_env");

    // Reopen without passing --vault-key-env (uses env name recorded in vault_key envelope)
    let reveal_env = clean_cmd(&home)
        .env("MY_AGENT_DEK", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--profile",
            "env_mode",
            "wallet",
            "reveal-mnemonic",
        ])
        .output()
        .unwrap();
    assert_eq!(reveal_env.status.code(), Some(0));
    assert_eq!(parse_json(&reveal_env.stdout)["phrase"], TEST_MNEMONIC);

    // C. key_file (auto-creates 0600 key file, unlocks without flag, rejects permissive mode)
    let key_file = data_dir.join("agent.key");
    let init_kf = clean_cmd(&home)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--profile",
            "file_mode",
            "--vault-key-file",
            key_file.to_str().unwrap(),
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "signet",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(init_kf.status.code(), Some(0));
    assert_eq!(parse_json(&init_kf.stdout)["vault_mode"], "key_file");
    assert!(key_file.exists());

    let reveal_kf = clean_cmd(&home)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--profile",
            "file_mode",
            "wallet",
            "reveal-mnemonic",
        ])
        .output()
        .unwrap();
    assert_eq!(reveal_kf.status.code(), Some(0));
    assert_eq!(parse_json(&reveal_kf.stdout)["phrase"], TEST_MNEMONIC);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&key_file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::set_permissions(&key_file, fs::Permissions::from_mode(0o644)).unwrap();
        let bad_perms = clean_cmd(&home)
            .args([
                "--agent",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--profile",
                "file_mode",
                "wallet",
                "reveal-mnemonic",
            ])
            .output()
            .unwrap();
        assert_err_envelope(&bad_perms, 10, "config", "config_error", false);
    }

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn legacy_v1_and_v2_vaults_migrate_cleanly_to_v3_and_unlock() {
    let home = unique_dir("migrate-home");
    let data_dir = unique_dir("migrate-data");
    fs::create_dir_all(&home).unwrap();
    let profiles_dir = data_dir.join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();

    for legacy_ver in [1u8, 2u8] {
        let profile_name = format!("legacy_v{legacy_ver}");
        let salt = "bGVnYWN5X3NhbHRfZml4dHVyZQ==";
        let (mem, iter, par) = if legacy_ver == 1 {
            (65_536_u32, 3_u32, 1_u32)
        } else {
            (32_768_u32, 1_u32, 1_u32)
        };
        let key = derive_argon2id_key(b"legacy-pass", salt.as_bytes(), mem, iter, par, 32)
            .expect("derive legacy key");
        let nonce_bytes = [0x42u8; 12];
        let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
        let ct = cipher
            .encrypt(&Nonce::from(nonce_bytes), TEST_MNEMONIC.as_bytes())
            .unwrap();
        let legacy_blob = json!({
            "salt": salt,
            "nonce": B64.encode(nonce_bytes),
            "ciphertext": B64.encode(ct),
            "version": legacy_ver
        })
        .to_string();

        let profile_json = json!({
            "version": legacy_ver,
            "scan_policy_version": 1,
            "network": "signet",
            "scheme": "dual",
            "payment_address_type": "native",
            "account_index": 0,
            "esplora_url": "https://esplora-signet.zincwallet.app",
            "ord_url": "https://ord-signet.zincwallet.app",
            "bitcoin_cli": "bitcoin-cli",
            "bitcoin_cli_args": ["-regtest"],
            "encrypted_mnemonic": legacy_blob,
            "mode": "seed",
            "accounts": {},
            "updated_at_unix": 1_700_000_000
        });
        fs::write(
            profiles_dir.join(format!("{profile_name}.json")),
            serde_json::to_vec_pretty(&profile_json).unwrap(),
        )
        .unwrap();

        // Opening legacy profile before migration fails with exit 10 + vault_migration_required
        let blocked = clean_cmd(&home)
            .env("ZINC_WALLET_PASSWORD", "legacy-pass")
            .args([
                "--agent",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--profile",
                &profile_name,
                "wallet",
                "reveal-mnemonic",
            ])
            .output()
            .unwrap();
        let err_json =
            assert_err_envelope(&blocked, 10, "config", "vault_migration_required", false);
        assert!(err_json["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("wallet migrate"));

        // Run `wallet migrate`
        let migrated = clean_cmd(&home)
            .env("ZINC_WALLET_PASSWORD", "legacy-pass")
            .args([
                "--agent",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--profile",
                &profile_name,
                "wallet",
                "migrate",
            ])
            .output()
            .unwrap();
        assert_eq!(migrated.status.code(), Some(0));
        let mig_json = parse_json(&migrated.stdout);
        assert_eq!(mig_json["ok"], true);
        assert_eq!(mig_json["migrated"], true);
        assert_eq!(mig_json["already_v3"], false);
        assert_eq!(mig_json["previous_version"], u64::from(legacy_ver));
        assert_eq!(mig_json["version"], 3);
        assert_eq!(mig_json["vault_mode"], "password_kek");

        // Now reveal-mnemonic succeeds with original phrase
        let reveal = clean_cmd(&home)
            .env("ZINC_WALLET_PASSWORD", "legacy-pass")
            .args([
                "--agent",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--profile",
                &profile_name,
                "wallet",
                "reveal-mnemonic",
            ])
            .output()
            .unwrap();
        assert_eq!(reveal.status.code(), Some(0));
        assert_eq!(parse_json(&reveal.stdout)["phrase"], TEST_MNEMONIC);

        // Second migrate is a no-op reporting already_v3: true
        let second = clean_cmd(&home)
            .env("ZINC_WALLET_PASSWORD", "legacy-pass")
            .args([
                "--agent",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--profile",
                &profile_name,
                "wallet",
                "migrate",
            ])
            .output()
            .unwrap();
        assert_eq!(second.status.code(), Some(0));
        let second_json = parse_json(&second.stdout);
        assert_eq!(second_json["migrated"], false);
        assert_eq!(second_json["already_v3"], true);
    }

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn bip39_passphrase_via_env_and_stdin_derives_distinct_taproot_address() {
    let home = unique_dir("passphrase-home");
    let data_dir = unique_dir("passphrase-data");
    fs::create_dir_all(&home).unwrap();

    // 1. Plain wallet (no passphrase)
    let plain_import = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "pw")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--profile",
            "plain",
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "signet",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(plain_import.status.code(), Some(0));
    assert_eq!(parse_json(&plain_import.stdout)["has_passphrase"], false);

    // 2. Passphrase via --passphrase-env (with leading/trailing spaces preserved!)
    let env_import = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "pw")
        .env("TEST_BIP39_PP", "  my secret passphrase  ")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--profile",
            "pp_env",
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "signet",
            "--passphrase-env",
            "TEST_BIP39_PP",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(env_import.status.code(), Some(0));
    assert_eq!(parse_json(&env_import.stdout)["has_passphrase"], true);

    // 3. Same passphrase via --passphrase-stdin
    let mut stdin_cmd = clean_cmd(&home);
    stdin_cmd
        .env("ZINC_WALLET_PASSWORD", "pw")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--profile",
            "pp_stdin",
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "signet",
            "--passphrase-stdin",
            "--overwrite",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = stdin_cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"  my secret passphrase  \n")
        .unwrap();
    let stdin_out = child.wait_with_output().unwrap();
    assert_eq!(stdin_out.status.code(), Some(0));
    assert_eq!(parse_json(&stdin_out.stdout)["has_passphrase"], true);

    // Verify wallet info exposes has_passphrase accurately
    let info_pp = clean_cmd(&home)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--profile",
            "pp_stdin",
            "wallet",
            "info",
        ])
        .output()
        .unwrap();
    assert_eq!(info_pp.status.code(), Some(0));
    assert_eq!(parse_json(&info_pp.stdout)["has_passphrase"], true);

    // Verify taproot addresses: pp_env == pp_stdin != plain
    let get_taproot = |prof: &str| -> String {
        let out = clean_cmd(&home)
            .env("ZINC_WALLET_PASSWORD", "pw")
            .args([
                "--agent",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--profile",
                prof,
                "address",
                "taproot",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0));
        parse_json(&out.stdout)["address"]
            .as_str()
            .unwrap()
            .to_string()
    };

    let addr_plain = get_taproot("plain");
    let addr_env = get_taproot("pp_env");
    let addr_stdin = get_taproot("pp_stdin");
    assert_ne!(
        addr_plain, addr_env,
        "BIP-39 passphrase must derive a different taproot address"
    );
    assert_eq!(
        addr_env, addr_stdin,
        "--passphrase-env and --passphrase-stdin with identical input must derive identical address"
    );

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

// ---------------------------------------------------------------------------
// 3. New commands: message sign/verify, schema, policy show, rune list
// ---------------------------------------------------------------------------

#[test]
fn message_sign_and_offline_verify_without_wallet_profile() {
    let home = unique_dir("msg-home");
    let signer_dir = unique_dir("msg-signer");
    let empty_verifier_dir = unique_dir("msg-empty-verifier");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&empty_verifier_dir).unwrap();

    let import = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "pw")
        .args([
            "--agent",
            "--data-dir",
            signer_dir.to_str().unwrap(),
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "signet",
            "--scheme",
            "dual",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(import.status.code(), Some(0));

    let addr_out = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "pw")
        .args([
            "--agent",
            "--data-dir",
            signer_dir.to_str().unwrap(),
            "address",
            "taproot",
        ])
        .output()
        .unwrap();
    let taproot_addr = parse_json(&addr_out.stdout)["address"]
        .as_str()
        .unwrap()
        .to_string();

    for fmt in ["bare-base64", "prefixed"] {
        let sign_out = clean_cmd(&home)
            .env("ZINC_WALLET_PASSWORD", "pw")
            .args([
                "--agent",
                "--data-dir",
                signer_dir.to_str().unwrap(),
                "message",
                "sign",
                "--address",
                &taproot_addr,
                "--message",
                "  exact payload  ",
                "--format",
                fmt,
            ])
            .output()
            .unwrap();
        assert_eq!(sign_out.status.code(), Some(0));
        let sign_json = parse_json(&sign_out.stdout);
        let sig = sign_json["signature"].as_str().unwrap();
        assert_eq!(sign_json["format"], fmt);
        assert_eq!(sign_json["scheme"], "bip322-simple");
        if fmt == "prefixed" {
            assert!(sig.starts_with("smp"));
        }

        // Verify offline in completely empty data_dir (NO wallet profile!)
        let verify_ok = clean_cmd(&home)
            .args([
                "--agent",
                "--data-dir",
                empty_verifier_dir.to_str().unwrap(),
                "message",
                "verify",
                "--address",
                &taproot_addr,
                "--message",
                "  exact payload  ",
                "--signature",
                sig,
            ])
            .output()
            .unwrap();
        assert_eq!(verify_ok.status.code(), Some(0));
        let v_ok_json = parse_json(&verify_ok.stdout);
        assert_eq!(v_ok_json["ok"], true);
        assert_eq!(v_ok_json["valid"], true);
        assert_eq!(v_ok_json["format"], fmt);

        // Tampered message fails verification (valid: false)
        let verify_bad = clean_cmd(&home)
            .args([
                "--agent",
                "--data-dir",
                empty_verifier_dir.to_str().unwrap(),
                "message",
                "verify",
                "--address",
                &taproot_addr,
                "--message",
                "exact payload",
                "--signature",
                sig,
            ])
            .output()
            .unwrap();
        assert_eq!(verify_bad.status.code(), Some(0));
        let v_bad_json = parse_json(&verify_bad.stdout);
        assert_eq!(v_bad_json["ok"], true);
        assert_eq!(v_bad_json["valid"], false);
    }

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&signer_dir);
    let _ = fs::remove_dir_all(&empty_verifier_dir);
}

#[test]
fn schema_command_full_and_filtered_returns_commands_errors_and_json_schemas() {
    let home = unique_dir("schema-home");
    fs::create_dir_all(&home).unwrap();

    let full = clean_cmd(&home)
        .args(["--agent", "schema"])
        .output()
        .unwrap();
    assert_eq!(full.status.code(), Some(0));
    let full_json = parse_json(&full.stdout);
    assert_eq!(full_json["ok"], true);
    assert_eq!(full_json["schema_version"], "1.0");
    assert_eq!(full_json["cli_version"], env!("CARGO_PKG_VERSION"));
    assert!(full_json["global_flags"].as_array().unwrap().len() >= 15);
    assert!(full_json["error_codes"].as_array().unwrap().len() >= 11);
    let schemas = full_json["schemas"].as_object().unwrap();
    for key in [
        "SuccessEnvelope",
        "ErrorEnvelope",
        "ErrorResponseEnvelope",
        "PsbtPolicy",
        "SpendingPolicy",
        "LoadedSpendingPolicy",
        "BtcBalance",
    ] {
        assert!(schemas.contains_key(key), "missing schema '{key}'");
    }

    let filtered = clean_cmd(&home)
        .args(["--agent", "schema", "psbt create"])
        .output()
        .unwrap();
    assert_eq!(filtered.status.code(), Some(0));
    let f_json = parse_json(&filtered.stdout);
    let cmds = f_json["commands"].as_array().unwrap();
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0]["name"], "psbt create");
    assert_eq!(cmds[0]["mutating"], true);
    assert_eq!(cmds[0]["requires_lock"], true);

    let unknown = clean_cmd(&home)
        .args(["--agent", "schema", "does-not-exist"])
        .output()
        .unwrap();
    assert_err_envelope(&unknown, 15, "not_found", "not_found", false);

    let _ = fs::remove_dir_all(&home);
}

// ---------------------------------------------------------------------------
// 4. Full httpmock Network E2E: sync chain/ordinals (sealed cache hit),
//    utxo list, rune list, tx list, wait tx-confirmed, doctor,
//    psbt create/analyze/sign/broadcast (--dry-run), Shield & SpendingPolicy
// ---------------------------------------------------------------------------

#[test]
fn httpmock_full_e2e_sync_sealed_cache_utxo_tx_wait_doctor_psbt_and_policy() {
    let home = unique_dir("e2e-home");
    let data_dir = unique_dir("e2e-data");
    fs::create_dir_all(&home).unwrap();
    // Use a 256-bit hex DEK (`ZINC_WALLET_KEY`) so repeated CLI invocations in this
    // multi-step E2E test avoid repeating Argon2id KDF in unoptimized debug builds.
    let e2e_dek = "b2".repeat(32);

    // 1. Import regtest dual wallet to discover its primary payment & taproot addresses
    let import = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "regtest",
            "--scheme",
            "dual",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(import.status.code(), Some(0));

    let pay_addr = parse_json(
        &clean_cmd(&home)
            .env("ZINC_WALLET_KEY", &e2e_dek)
            .args([
                "--agent",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "address",
                "payment",
            ])
            .output()
            .unwrap()
            .stdout,
    )["address"]
        .as_str()
        .unwrap()
        .to_string();

    let tap_addr = parse_json(
        &clean_cmd(&home)
            .env("ZINC_WALLET_KEY", &e2e_dek)
            .args([
                "--agent",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "address",
                "taproot",
            ])
            .output()
            .unwrap()
            .stdout,
    )["address"]
        .as_str()
        .unwrap()
        .to_string();

    let recipient_addr = parse_json(
        &clean_cmd(&home)
            .env("ZINC_WALLET_KEY", &e2e_dek)
            .args([
                "--agent",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "address",
                "payment",
                "--index",
                "5",
            ])
            .output()
            .unwrap()
            .stdout,
    )["address"]
        .as_str()
        .unwrap()
        .to_string();

    // 2. Start httpmock Esplora + Ord backends funded with 1 cardinal UTXO (100k) + 1 inscribed UTXO (546)
    let backends = FundedMockBackends::start(&pay_addr, &tap_addr);
    let esplora_url = backends.esplora.base_url();
    let ord_url = backends.ord.base_url();

    // Re-import with custom mock URLs persisted in profile
    let reimport = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--esplora-url",
            &esplora_url,
            "--ord-url",
            &ord_url,
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "regtest",
            "--scheme",
            "dual",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(reimport.status.code(), Some(0));

    // 3. `doctor` honoring custom --esplora-url / --ord-url
    let doctor_out = clean_cmd(&home)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--esplora-url",
            &esplora_url,
            "--ord-url",
            &ord_url,
            "doctor",
        ])
        .output()
        .unwrap();
    assert_eq!(doctor_out.status.code(), Some(0));
    let doctor_json = parse_json(&doctor_out.stdout);
    assert_eq!(doctor_json["ok"], true);
    assert_eq!(doctor_json["healthy"], true);
    assert_eq!(doctor_json["esplora_reachable"], true);
    assert_eq!(doctor_json["ord_reachable"], true);
    assert_eq!(
        doctor_json["ord_indexing_height"],
        u64::from(backends.block_height)
    );

    // 4. `sync chain`
    let sync_chain_out = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sync",
            "chain",
        ])
        .output()
        .unwrap();
    assert_eq!(
        sync_chain_out.status.code(),
        Some(0),
        "sync chain failed: stdout={} stderr={}",
        String::from_utf8_lossy(&sync_chain_out.stdout),
        String::from_utf8_lossy(&sync_chain_out.stderr)
    );
    assert_eq!(parse_json(&sync_chain_out.stdout)["ok"], true);

    // 5. `sync ordinals` run 1 -> sealed_cache_hit: false; run 2 -> sealed_cache_hit: true
    let sync_ord_1 = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sync",
            "ordinals",
        ])
        .output()
        .unwrap();
    assert_eq!(
        sync_ord_1.status.code(),
        Some(0),
        "sync ordinals 1 failed: stdout={} stderr={}",
        String::from_utf8_lossy(&sync_ord_1.stdout),
        String::from_utf8_lossy(&sync_ord_1.stderr)
    );
    let ord1_json = parse_json(&sync_ord_1.stdout);
    assert_eq!(ord1_json["ok"], true);
    assert_eq!(ord1_json["inscriptions"], 1);
    assert_eq!(
        ord1_json["ord_indexed_height"],
        u64::from(backends.block_height)
    );
    assert_eq!(ord1_json["sealed_cache_hit"], false);

    let wallet_info_after_ord = parse_json(
        &clean_cmd(&home)
            .args([
                "--agent",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "wallet",
                "info",
            ])
            .output()
            .unwrap()
            .stdout,
    );
    assert_eq!(wallet_info_after_ord["has_sealed_ord_cache"], true);

    let sync_ord_2 = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sync",
            "ordinals",
        ])
        .output()
        .unwrap();
    assert_eq!(sync_ord_2.status.code(), Some(0));
    let ord2_json = parse_json(&sync_ord_2.stdout);
    assert_eq!(ord2_json["ok"], true);
    assert_eq!(ord2_json["inscriptions"], 1);
    assert_eq!(ord2_json["sealed_cache_hit"], true);

    // 6. `utxo list` (cached, --limit, --sync --spendable-only)
    let utxo_all = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "utxo",
            "list",
            "--sync",
        ])
        .output()
        .unwrap();
    assert_eq!(utxo_all.status.code(), Some(0));
    let utxo_all_json = parse_json(&utxo_all.stdout);
    assert_eq!(utxo_all_json["synced"], true);
    assert_eq!(utxo_all_json["cached"], false);
    assert_eq!(utxo_all_json["utxos"].as_array().unwrap().len(), 2);

    let utxo_limited = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "utxo",
            "list",
            "--limit",
            "1",
        ])
        .output()
        .unwrap();
    assert_eq!(utxo_limited.status.code(), Some(0));
    let utxo_lim_json = parse_json(&utxo_limited.stdout);
    assert_eq!(utxo_lim_json["cached"], true);
    assert_eq!(utxo_lim_json["utxos"].as_array().unwrap().len(), 1);

    let utxo_spendable = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "utxo",
            "list",
            "--sync",
            "--spendable-only",
        ])
        .output()
        .unwrap();
    assert_eq!(utxo_spendable.status.code(), Some(0));
    let utxo_spend_json = parse_json(&utxo_spendable.stdout);
    let spendable_list = utxo_spend_json["utxos"].as_array().unwrap();
    assert_eq!(
        spendable_list.len(),
        1,
        "--spendable-only must exclude the inscribed 546-sat taproot UTXO"
    );
    assert_eq!(spendable_list[0]["valueSats"], 100_000);

    // 7. `rune list` (cached/empty + --limit)
    let rune_empty = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "rune",
            "list",
            "--limit",
            "5",
        ])
        .output()
        .unwrap();
    assert_eq!(rune_empty.status.code(), Some(0));
    let rune_json = parse_json(&rune_empty.stdout);
    assert_eq!(rune_json["ok"], true);
    assert_eq!(rune_json["cached"], true);
    assert_eq!(rune_json["runes"].as_array().unwrap().len(), 0);

    // 8. `tx list` via ActivityPager
    let tx_list_out = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "tx",
            "list",
            "--limit",
            "10",
        ])
        .output()
        .unwrap();
    assert_eq!(tx_list_out.status.code(), Some(0));
    let tx_list_json = parse_json(&tx_list_out.stdout);
    let txs = tx_list_json["transactions"].as_array().unwrap();
    assert!(
        txs.iter()
            .any(|t| t["txid"].as_str() == Some(backends.funding_txid.as_str())),
        "expected funding txid in tx list; got {tx_list_json}"
    );

    // 9. `wait tx-confirmed` via Esplora
    let wait_tx = clean_cmd(&home)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "wait",
            "tx-confirmed",
            "--txid",
            &backends.funding_txid,
            "--timeout-secs",
            "5",
            "--poll-secs",
            "1",
        ])
        .output()
        .unwrap();
    assert_eq!(wait_tx.status.code(), Some(0));
    let wait_json = parse_json(&wait_tx.stdout);
    assert_eq!(wait_json["confirmed"], true);
    assert_eq!(wait_json["txid"], backends.funding_txid);
    assert_eq!(wait_json["confirmation_time"], 1_700_000_200);

    // 10. `psbt create --dry-run` (must NOT write --out-file)
    let dry_out_file = data_dir.join("should-not-exist.psbt");
    let create_dry = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "create",
            "--to",
            &recipient_addr,
            "--amount-sats",
            "10000",
            "--fee-rate",
            "2.5",
            "--out-file",
            dry_out_file.to_str().unwrap(),
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert_eq!(create_dry.status.code(), Some(0));
    let create_dry_json = parse_json(&create_dry.stdout);
    assert_eq!(create_dry_json["dry_run"], true);
    assert_eq!(create_dry_json["psbt_sha256"].as_str().unwrap().len(), 64);
    assert!(
        !dry_out_file.exists(),
        "--dry-run must not write --out-file"
    );
    let unsigned_psbt = create_dry_json["psbt"].as_str().unwrap().to_string();

    // 11. `psbt analyze --offline` reports unverified assets (`assets_verified: false` -> medium risk)
    let analyze_offline = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "analyze",
            "--offline",
            "--psbt",
            &unsigned_psbt,
        ])
        .output()
        .unwrap();
    assert_eq!(analyze_offline.status.code(), Some(0));
    let offline_json = parse_json(&analyze_offline.stdout);
    assert_eq!(offline_json["analysis"]["assets_verified"], false);
    assert_eq!(offline_json["safe_to_send"], false);
    assert_eq!(offline_json["inscription_risk"], "medium");

    // 12. Live `psbt analyze` (verified) -> safe_to_send: true, inscription_risk: "none"
    let analyze_live = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "analyze",
            "--psbt",
            &unsigned_psbt,
        ])
        .output()
        .unwrap();
    assert_eq!(analyze_live.status.code(), Some(0));
    let live_json = parse_json(&analyze_live.stdout);
    assert_eq!(live_json["analysis"]["assets_verified"], true);
    assert_eq!(live_json["safe_to_send"], true);
    assert_eq!(live_json["inscription_risk"], "none");

    // 13. `psbt sign --finalize` + `psbt broadcast --dry-run` (never hits POST /tx)
    let broadcast_mock = backends.esplora.mock(|when, then| {
        when.method(POST).path("/tx");
        then.status(200).body("unexpected");
    });

    let sign_out = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &unsigned_psbt,
            "--finalize",
        ])
        .output()
        .unwrap();
    assert_eq!(sign_out.status.code(), Some(0));
    let sign_json = parse_json(&sign_out.stdout);
    assert_eq!(sign_json["dry_run"], false);
    assert_eq!(sign_json["safe_to_send"], true);
    let signed_psbt = sign_json["psbt"].as_str().unwrap().to_string();

    let bcast_dry = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "broadcast",
            "--psbt",
            &signed_psbt,
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert_eq!(bcast_dry.status.code(), Some(0));
    let bcast_dry_json = parse_json(&bcast_dry.stdout);
    assert_eq!(bcast_dry_json["dry_run"], true);
    assert_eq!(bcast_dry_json["txid"].as_str().unwrap().len(), 64);
    assert_eq!(bcast_dry_json["psbt_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(
        broadcast_mock.hits(),
        0,
        "psbt broadcast --dry-run must NEVER POST /tx"
    );

    // 14. Inscription-burn PSBT blocked under default `--agent` (strict mode) with exit 14!
    let burn_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(backends.funding_tx.compute_txid(), 1),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(0),
            script_pubkey: ScriptBuf::new_op_return([]),
        }],
    };
    let mut burn_psbt = Psbt::from_unsigned_tx(burn_tx).unwrap();
    burn_psbt.inputs[0].witness_utxo = Some(backends.funding_tx.output[1].clone());
    let burn_psbt_b64 = B64.encode(burn_psbt.serialize());

    let burn_blocked = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &burn_psbt_b64,
            "--dry-run",
        ])
        .output()
        .unwrap();
    let burn_err = assert_err_envelope(&burn_blocked, 14, "policy", "policy_blocked", false);
    assert!(
        burn_err["error"]["message"]
            .as_str()
            .unwrap()
            .contains(&backends.inscription_id),
        "strict policy block message should cite burned inscription id; got {burn_err}"
    );

    // 15. SpendingPolicy (`<data_dir>/policy.json`) + `policy show` + unbypassable by `--policy-mode warn`
    fs::write(
        data_dir.join("policy.json"),
        json!({
            "max_sats_per_tx": 5_000,
            "max_fee_rate_sat_vb": 5.0,
            "allow_broadcast": false
        })
        .to_string(),
    )
    .unwrap();

    let policy_show = clean_cmd(&home)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "policy",
            "show",
        ])
        .output()
        .unwrap();
    assert_eq!(policy_show.status.code(), Some(0));
    let ps_json = parse_json(&policy_show.stdout);
    assert_eq!(ps_json["effective"]["max_sats_per_tx"], 5_000);
    assert_eq!(ps_json["effective"]["max_fee_rate_sat_vb"], 5.0);
    assert_eq!(ps_json["effective"]["allow_broadcast"], false);

    // `--policy-mode warn` CANNOT bypass max_sats_per_tx
    let over_spend = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--policy-mode",
            "warn",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "create",
            "--to",
            &recipient_addr,
            "--amount-sats",
            "10000",
            "--fee-rate",
            "1",
        ])
        .output()
        .unwrap();
    let os_err = assert_err_envelope(&over_spend, 14, "policy", "spending_policy_blocked", false);
    assert!(os_err["error"]["hint"]
        .as_str()
        .unwrap()
        .contains("policy show"));

    // `--policy-mode warn` CANNOT bypass max_fee_rate_sat_vb
    let over_fee = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--policy-mode",
            "warn",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "create",
            "--to",
            &recipient_addr,
            "--amount-sats",
            "1000",
            "--fee-rate",
            "10.0",
        ])
        .output()
        .unwrap();
    assert_err_envelope(&over_fee, 14, "policy", "spending_policy_blocked", false);

    // `--policy-mode warn` CANNOT bypass allow_broadcast=false
    let bcast_blocked = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &e2e_dek)
        .args([
            "--agent",
            "--policy-mode",
            "warn",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "broadcast",
            "--psbt",
            &signed_psbt,
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert_err_envelope(
        &bcast_blocked,
        14,
        "policy",
        "spending_policy_blocked",
        false,
    );

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn message_sign_and_verify_with_message_stdin_preserves_exact_newlines() {
    let home = unique_dir("msg-stdin-home");
    let data_dir = unique_dir("msg-stdin-data");
    fs::create_dir_all(&home).unwrap();
    let dek_hex = "b2".repeat(32);

    let import = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--vault-key-env",
            "ZINC_WALLET_KEY",
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "regtest",
            "--scheme",
            "dual",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(import.status.code(), Some(0));

    let taproot_addr = parse_json(
        &clean_cmd(&home)
            .env("ZINC_WALLET_KEY", &dek_hex)
            .args([
                "--agent",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "address",
                "taproot",
            ])
            .output()
            .unwrap()
            .stdout,
    )["address"]
        .as_str()
        .unwrap()
        .to_string();

    let payment_addr = parse_json(
        &clean_cmd(&home)
            .env("ZINC_WALLET_KEY", &dek_hex)
            .args([
                "--agent",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "address",
                "payment",
            ])
            .output()
            .unwrap()
            .stdout,
    )["address"]
        .as_str()
        .unwrap()
        .to_string();

    // Multiline UTF-8 login challenge with intentional trailing newline + indentation.
    let challenge = "Sign in to example.org\nNonce: 9f8e7d6c\n  exact spaces preserved\n";

    for addr in [&taproot_addr, &payment_addr] {
        let mut child = clean_cmd(&home)
            .env("ZINC_WALLET_KEY", &dek_hex)
            .args([
                "--agent",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "message",
                "sign",
                "--address",
                addr,
                "--message-stdin",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(challenge.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "stdout={}, stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let sign_json = parse_json(&out.stdout);
        assert_eq!(sign_json["ok"], true);
        assert_eq!(sign_json["command"], "message sign");
        assert_eq!(sign_json["address"], addr.as_str());
        assert_eq!(sign_json["message"], challenge);
        let sig = sign_json["signature"].as_str().unwrap().to_string();
        assert!(!sig.is_empty());

        // Offline verify via --message-stdin with exact bytes must succeed.
        let mut verify_child = clean_cmd(&home)
            .args([
                "--agent",
                "--network",
                "regtest",
                "message",
                "verify",
                "--address",
                addr,
                "--message-stdin",
                "--signature",
                &sig,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        verify_child
            .stdin
            .take()
            .unwrap()
            .write_all(challenge.as_bytes())
            .unwrap();
        let verify_out = verify_child.wait_with_output().unwrap();
        assert_eq!(verify_out.status.code(), Some(0));
        assert_eq!(parse_json(&verify_out.stdout)["valid"], true);

        // Stripping the trailing newline MUST fail verification (proving exact bytes were signed).
        let trimmed = challenge.trim_end_matches('\n');
        let verify_trimmed = clean_cmd(&home)
            .args([
                "--agent",
                "--network",
                "regtest",
                "message",
                "verify",
                "--address",
                addr,
                "--message",
                trimmed,
                "--signature",
                &sig,
            ])
            .output()
            .unwrap();
        assert_eq!(verify_trimmed.status.code(), Some(0));
        assert_eq!(parse_json(&verify_trimmed.stdout)["valid"], false);
    }

    // Reject conflicting --message + --message-stdin and --password-stdin + --message-stdin.
    let conflict = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "message",
            "sign",
            "--address",
            &taproot_addr,
            "--message",
            "hi",
            "--message-stdin",
        ])
        .output()
        .unwrap();
    assert_err_envelope(&conflict, 2, "invalid", "invalid_input", false);

    let stdin_conflict = clean_cmd(&home)
        .args([
            "--agent",
            "--password-stdin",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "message",
            "sign",
            "--address",
            &taproot_addr,
            "--message-stdin",
        ])
        .output()
        .unwrap();
    assert_err_envelope(&stdin_conflict, 2, "invalid", "invalid_input", false);

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn buyer_marketplace_purchase_psbt_with_foreign_0x83_and_runestone_signs_in_strict_mode() {
    let home = unique_dir("buyer-0x83-home");
    let data_dir = unique_dir("buyer-0x83-data");
    fs::create_dir_all(&home).unwrap();
    let dek_hex = "c3".repeat(32);

    // Import buyer wallet on regtest (dual: taproot ordinals/runes + native segwit payment).
    let import = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--vault-key-env",
            "ZINC_WALLET_KEY",
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "regtest",
            "--scheme",
            "dual",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(import.status.code(), Some(0));

    let payment_addr = parse_json(
        &clean_cmd(&home)
            .env("ZINC_WALLET_KEY", &dek_hex)
            .args([
                "--agent",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "address",
                "payment",
            ])
            .output()
            .unwrap()
            .stdout,
    )["address"]
        .as_str()
        .unwrap()
        .to_string();

    let taproot_addr = parse_json(
        &clean_cmd(&home)
            .env("ZINC_WALLET_KEY", &dek_hex)
            .args([
                "--agent",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "address",
                "taproot",
            ])
            .output()
            .unwrap()
            .stdout,
    )["address"]
        .as_str()
        .unwrap()
        .to_string();

    let backends = FundedMockBackends::start(&payment_addr, &taproot_addr);

    // Re-import pointing at our mock Esplora + Ord servers so live sync + reconciliation succeed.
    let reimport = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--vault-key-env",
            "ZINC_WALLET_KEY",
            "--esplora-url",
            &backends.esplora.base_url(),
            "--ord-url",
            &backends.ord.base_url(),
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "regtest",
            "--scheme",
            "dual",
            "--overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(reimport.status.code(), Some(0));

    // Build a realistic marketplace Rune purchase PSBT:
    // - Input 0: foreign seller Taproot input ALREADY marked PSBT_IN_SIGHASH_TYPE = 0x83
    //            (SINGLE|ANYONECANPAY) with a 65-byte foreign tap_key_sig ending in 0x83.
    // - Input 1: buyer's confirmed clean cardinal P2WPKH UTXO (100,000 sats, funding_tx:0).
    // - Output 0: seller BTC payout (50,546 sats).
    // - Output 1: valid Runestone OP_RETURN OP_13 setting pointer = 2 (buyer taproot output).
    // - Output 2: buyer taproot receive output (546 sats).
    // - Output 3: buyer payment change output (48,000 sats).
    let seller_xonly =
        bitcoin::XOnlyPublicKey::from_slice(&[0x02; 32]).expect("valid foreign xonly pubkey");
    let seller_spk = ScriptBuf::new_p2tr_tweaked(
        bitcoin::key::TweakedPublicKey::dangerous_assume_tweaked(seller_xonly),
    );
    let buyer_tap_spk = Address::from_str(&taproot_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();
    let buyer_pay_spk = Address::from_str(&payment_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();

    let runestone_spk = bitcoin::blockdata::script::Builder::new()
        .push_opcode(bitcoin::opcodes::all::OP_RETURN)
        .push_opcode(bitcoin::opcodes::all::OP_PUSHNUM_13)
        .push_slice([22u8, 2u8]) // tag 22 (Pointer) -> output index 2
        .into_script();

    let seller_funding_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x44; 32]), 0),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(546),
            script_pubkey: seller_spk.clone(),
        }],
    };
    let seller_outpoint = OutPoint::new(seller_funding_tx.compute_txid(), 0);
    let buyer_outpoint = OutPoint::new(backends.funding_tx.compute_txid(), 0);

    let purchase_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![
            TxIn {
                previous_output: seller_outpoint,
                ..Default::default()
            },
            TxIn {
                previous_output: buyer_outpoint,
                ..Default::default()
            },
        ],
        output: vec![
            TxOut {
                value: Amount::from_sat(50_546),
                script_pubkey: seller_spk.clone(),
            },
            TxOut {
                value: Amount::from_sat(0),
                script_pubkey: runestone_spk,
            },
            TxOut {
                value: Amount::from_sat(546),
                script_pubkey: buyer_tap_spk,
            },
            TxOut {
                value: Amount::from_sat(48_000),
                script_pubkey: buyer_pay_spk,
            },
        ],
    };

    let mut psbt = Psbt::from_unsigned_tx(purchase_tx).unwrap();
    // Foreign input #0: witness_utxo + non_witness_utxo (authenticated prevout for P2WPKH fee defense)
    // + PSBT_IN_SIGHASH_TYPE = 0x83 + foreign tap_key_sig.
    let foreign_sig = bitcoin::taproot::Signature {
        signature: bitcoin::secp256k1::schnorr::Signature::from_slice(&[0x55; 64]).unwrap(),
        sighash_type: bitcoin::TapSighashType::SinglePlusAnyoneCanPay,
    };
    psbt.inputs[0].witness_utxo = Some(seller_funding_tx.output[0].clone());
    psbt.inputs[0].non_witness_utxo = Some(seller_funding_tx);
    psbt.inputs[0].sighash_type = Some(bitcoin::psbt::PsbtSighashType::from_u32(0x83));
    psbt.inputs[0].tap_key_sig = Some(foreign_sig);

    // Wallet input #1: clean cardinal P2WPKH prevout (non_witness_utxo required for non-Taproot authentication)
    psbt.inputs[1].witness_utxo = Some(backends.funding_tx.output[0].clone());
    psbt.inputs[1].non_witness_utxo = Some(backends.funding_tx.clone());

    let purchase_psbt_b64 = B64.encode(psbt.serialize());

    // Sign ONLY input 1 via --psbt-stdin in default `--agent` mode (`--policy-mode strict`).
    let mut child = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt-stdin",
            "--sign-inputs",
            "1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(purchase_psbt_b64.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "buyer purchase PSBT with foreign 0x83 input #0 must succeed in strict mode; stdout={}, stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let sign_json = parse_json(&out.stdout);
    assert_eq!(sign_json["ok"], true);
    assert_eq!(sign_json["safe_to_send"], true);
    assert_eq!(sign_json["inscription_risk"], "none");

    // Verify signed PSBT preserves foreign input #0 (0x83 + sig) untouched and signed input #1.
    let signed_bytes = B64
        .decode(sign_json["psbt"].as_str().unwrap().trim())
        .unwrap();
    let signed_psbt = Psbt::deserialize(&signed_bytes).unwrap();
    assert_eq!(
        signed_psbt.inputs[0].sighash_type,
        Some(bitcoin::psbt::PsbtSighashType::from_u32(0x83)),
        "foreign input #0 sighash_type 0x83 must be preserved unchanged"
    );
    assert_eq!(
        signed_psbt.inputs[0].tap_key_sig,
        Some(foreign_sig),
        "foreign input #0 tap_key_sig must be preserved unchanged"
    );
    assert!(
        !signed_psbt.inputs[1].partial_sigs.is_empty(),
        "selected buyer input #1 must be signed"
    );

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}
