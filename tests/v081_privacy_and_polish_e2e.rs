use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bitcoin::bip32::{DerivationPath, Fingerprint, Xpriv, Xpub};
use bitcoin::hashes::{sha256, Hash};
use bitcoin::key::{Keypair, Secp256k1};
use bitcoin::psbt::{Psbt, PsbtSighashType};
use bitcoin::secp256k1::{PublicKey as SecpPublicKey, SecretKey};
use bitcoin::{
    Address, Amount, Network, OutPoint, ScriptBuf, TapSighashType, Transaction, TxIn, TxOut, Txid,
    XOnlyPublicKey,
};
use httpmock::prelude::*;
use httpmock::Mock;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};
use zinc_core::{AddressScheme, WalletBuilder, ZincMnemonic};

const BIN: &str = env!("CARGO_BIN_EXE_zinc-cli");
const TEST_MNEMONIC: &str =
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const BLOCK_HEIGHT: u32 = 1;
const BLOCK_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000081";
const BLOCK_TIME: u64 = 1_700_002_000;

fn unique_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "zinc-cli-v081-{prefix}-{}-{nanos}",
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
    let text = String::from_utf8_lossy(bytes);
    for line in text.lines().rev() {
        let trimmed = line.trim();
        if trimmed.starts_with('{') {
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                return val;
            }
        }
    }
    panic!("No JSON envelope found in output: {text}");
}

fn assert_err_envelope(
    output: &std::process::Output,
    expected_exit: i32,
    expected_type: &str,
    expected_code: &str,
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
    json
}

fn scripthash_hex(script: &ScriptBuf) -> String {
    sha256::Hash::hash(script.as_bytes()).to_string()
}

fn sha256_bytes_hex(bytes: &[u8]) -> String {
    sha256::Hash::hash(bytes).to_string()
}

fn esplora_tx_json(tx: &Transaction) -> Value {
    let txid = tx.compute_txid().to_string();
    let vin: Vec<Value> = tx
        .input
        .iter()
        .map(|txin| {
            json!({
                "txid": txin.previous_output.txid.to_string(),
                "vout": txin.previous_output.vout,
                "prevout": {
                    "scriptpubkey": "00140000000000000000000000000000000000000000",
                    "scriptpubkey_asm": "",
                    "scriptpubkey_type": "v0_p2wpkh",
                    "value": 2_000_000
                },
                "scriptsig": "",
                "scriptsig_asm": "",
                "witness": [],
                "is_coinbase": false,
                "sequence": txin.sequence.to_consensus_u32()
            })
        })
        .collect();
    let vout: Vec<Value> = tx
        .output
        .iter()
        .map(|txout| {
            json!({
                "scriptpubkey": hex::encode(txout.script_pubkey.as_bytes()),
                "scriptpubkey_asm": "",
                "scriptpubkey_type": if txout.script_pubkey.is_p2tr() { "v1_p2tr" } else { "v0_p2wpkh" },
                "value": txout.value.to_sat()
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
        "fee": 500,
        "status": {
            "confirmed": true,
            "block_height": BLOCK_HEIGHT,
            "block_hash": BLOCK_HASH,
            "block_time": BLOCK_TIME
        }
    })
}

struct OrdOutputSpec {
    outpoint: String,
    txid: String,
    addr: String,
    value: u64,
    sat_start: u64,
    runes: Value,
}

fn register_esplora_base<'a>(esplora: &'a MockServer, txs: &[&Transaction]) -> Vec<Mock<'a>> {
    let genesis_hash = "0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206";
    let mut mocks = Vec::new();

    mocks.push(esplora.mock(|when, then| {
        when.method(GET).path("/blocks/tip/hash");
        then.status(200).body(BLOCK_HASH);
    }));
    mocks.push(esplora.mock(|when, then| {
        when.method(GET).path("/blocks/tip/height");
        then.status(200).body(BLOCK_HEIGHT.to_string());
    }));
    mocks.push(esplora.mock(|when, then| {
        when.method(GET).path("/block-height/0");
        then.status(200).body(genesis_hash);
    }));
    mocks.push(esplora.mock(|when, then| {
        when.method(GET)
            .path(format!("/block-height/{BLOCK_HEIGHT}"));
        then.status(200).body(BLOCK_HASH);
    }));
    mocks.push(esplora.mock(|when, then| {
        when.method(GET).path(format!("/block/{BLOCK_HASH}/status"));
        then.status(200)
            .header("content-type", "application/json")
            .body(format!(
                r#"{{"in_best_chain":true,"height":{BLOCK_HEIGHT},"next_best":null}}"#
            ));
    }));
    let blocks_body = json!([{
        "id": BLOCK_HASH,
        "height": BLOCK_HEIGHT,
        "version": 1,
        "timestamp": BLOCK_TIME,
        "tx_count": txs.len(),
        "size": 200,
        "weight": 800,
        "merkle_root": "0000000000000000000000000000000000000000000000000000000000000000",
        "previousblockhash": genesis_hash,
        "mediantime": BLOCK_TIME,
        "nonce": 0,
        "bits": 0,
        "difficulty": 1
    }])
    .to_string();
    let blocks_body_clone = blocks_body.clone();
    mocks.push(esplora.mock(|when, then| {
        when.method(GET).path("/blocks");
        then.status(200)
            .header("content-type", "application/json")
            .body(blocks_body);
    }));
    mocks.push(esplora.mock(|when, then| {
        when.method(GET).path(format!("/blocks/{BLOCK_HEIGHT}"));
        then.status(200)
            .header("content-type", "application/json")
            .body(blocks_body_clone);
    }));

    let mut sh_txs: HashMap<String, Vec<Value>> = HashMap::new();
    let mut sh_utxos: HashMap<String, Vec<Value>> = HashMap::new();
    let mut sh_funded: HashMap<String, (usize, u64)> = HashMap::new();

    for tx in txs {
        let txid = tx.compute_txid().to_string();
        let tx_json = esplora_tx_json(tx);
        let raw_bytes = bitcoin::consensus::encode::serialize(tx);
        let outspends: Vec<Value> = tx.output.iter().map(|_| json!({"spent": false})).collect();

        mocks.push(esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{txid}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(tx_json.to_string());
        }));
        mocks.push(esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{txid}/raw"));
            then.status(200)
                .header("content-type", "application/octet-stream")
                .body(raw_bytes.clone());
        }));
        mocks.push(esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{txid}/hex"));
            then.status(200).body(hex::encode(&raw_bytes));
        }));
        mocks.push(esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{txid}/status"));
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!({
                        "confirmed": true,
                        "block_height": BLOCK_HEIGHT,
                        "block_hash": BLOCK_HASH,
                        "block_time": BLOCK_TIME
                    })
                    .to_string(),
                );
        }));
        mocks.push(esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{txid}/outspends"));
            then.status(200)
                .header("content-type", "application/json")
                .body(json!(outspends).to_string());
        }));

        for (vout_idx, txout) in tx.output.iter().enumerate() {
            mocks.push(esplora.mock(|when, then| {
                when.method(GET)
                    .path(format!("/tx/{txid}/outspend/{vout_idx}"));
                then.status(200)
                    .header("content-type", "application/json")
                    .body(r#"{"spent":false}"#);
            }));
            if txout.script_pubkey.is_op_return() {
                continue;
            }
            let sh = scripthash_hex(&txout.script_pubkey);
            let value = txout.value.to_sat();
            let entry = sh_txs.entry(sh.clone()).or_default();
            if !entry.iter().any(|v| v["txid"] == txid) {
                entry.push(tx_json.clone());
            }
            let funded = sh_funded.entry(sh.clone()).or_default();
            funded.0 += 1;
            funded.1 += value;
            sh_utxos.entry(sh).or_default().push(json!({
                "txid": txid,
                "vout": vout_idx,
                "status": {
                    "confirmed": true,
                    "block_height": BLOCK_HEIGHT,
                    "block_hash": BLOCK_HASH,
                    "block_time": BLOCK_TIME
                },
                "value": value
            }));
        }
    }

    for (sh, txs_val) in &sh_txs {
        let utxos_val = sh_utxos.get(sh).cloned().unwrap_or_default();
        let (funded_count, funded_sum) = sh_funded.get(sh).copied().unwrap_or_default();
        let stats_body = json!({
            "chain_stats": {
                "funded_txo_count": funded_count,
                "funded_txo_sum": funded_sum,
                "spent_txo_count": 0,
                "spent_txo_sum": 0,
                "tx_count": txs_val.len()
            },
            "mempool_stats": {
                "funded_txo_count": 0,
                "funded_txo_sum": 0,
                "spent_txo_count": 0,
                "spent_txo_sum": 0,
                "tx_count": 0
            }
        })
        .to_string();
        let utxos_body = json!(utxos_val).to_string();
        let txs_body = json!(txs_val).to_string();
        let chain_body = txs_body.clone();
        mocks.push(esplora.mock(|when, then| {
            when.method(GET).path(format!("/scripthash/{sh}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(stats_body);
        }));
        mocks.push(esplora.mock(|when, then| {
            when.method(GET).path(format!("/scripthash/{sh}/utxo"));
            then.status(200)
                .header("content-type", "application/json")
                .body(utxos_body);
        }));
        mocks.push(esplora.mock(|when, then| {
            when.method(GET).path(format!("/scripthash/{sh}/txs"));
            then.status(200)
                .header("content-type", "application/json")
                .body(txs_body);
        }));
        mocks.push(esplora.mock(|when, then| {
            when.method(GET).path(format!("/scripthash/{sh}/txs/chain"));
            then.status(200)
                .header("content-type", "application/json")
                .body(chain_body);
        }));
        mocks.push(esplora.mock(|when, then| {
            when.method(GET)
                .path(format!("/scripthash/{sh}/txs/mempool"));
            then.status(200)
                .header("content-type", "application/json")
                .body("[]");
        }));
    }

    mocks.push(esplora.mock(|when, then| {
        when.method(GET)
            .path_matches(httpmock::Regex::new(r"^/tx/[^/]+/outspend/\d+$").unwrap());
        then.status(200)
            .header("content-type", "application/json")
            .body(r#"{"spent":false}"#);
    }));
    let batch_outspends: Vec<Vec<Value>> = txs
        .iter()
        .map(|tx| tx.output.iter().map(|_| json!({"spent": false})).collect())
        .collect();
    mocks.push(esplora.mock(|when, then| {
        when.method(GET).path("/txs/outspends");
        then.status(200)
            .header("content-type", "application/json")
            .body(json!(batch_outspends).to_string());
    }));
    mocks.push(esplora.mock(|when, then| {
        when.method(GET)
            .path_matches(httpmock::Regex::new(r"^/scripthash/[^/]+/utxo$").unwrap());
        then.status(200)
            .header("content-type", "application/json")
            .body("[]");
    }));
    mocks.push(esplora.mock(|when, then| {
        when.method(GET)
            .path_matches(httpmock::Regex::new(r"^/scripthash/[^/]+/txs").unwrap());
        then.status(200)
            .header("content-type", "application/json")
            .body("[]");
    }));
    mocks.push(esplora.mock(|when, then| {
        when.method(GET)
            .path_matches(httpmock::Regex::new(r"^/scripthash/[^/]+$").unwrap());
        then.status(200)
            .header("content-type", "application/json")
            .body(
                json!({
                    "chain_stats": {
                        "funded_txo_count": 0, "funded_txo_sum": 0,
                        "spent_txo_count": 0, "spent_txo_sum": 0, "tx_count": 0
                    },
                    "mempool_stats": {
                        "funded_txo_count": 0, "funded_txo_sum": 0,
                        "spent_txo_count": 0, "spent_txo_sum": 0, "tx_count": 0
                    }
                })
                .to_string(),
            );
    }));

    mocks
}

fn register_ord_base(
    ord: &MockServer,
    runes: &[(&str, &str)],
    wallet_outputs: &[OrdOutputSpec],
    extra_outputs: &[OrdOutputSpec],
) {
    ord.mock(|when, then| {
        when.method(GET).path("/blockheight");
        then.status(200).body(BLOCK_HEIGHT.to_string());
    });
    ord.mock(|when, then| {
        when.method(GET).path("/blockhash");
        then.status(200).body(BLOCK_HASH);
    });
    ord.mock(|when, then| {
        when.method(GET).path(format!("/blockhash/{BLOCK_HEIGHT}"));
        then.status(200).body(BLOCK_HASH);
    });
    ord.mock(|when, then| {
        when.method(GET).path("/status");
        then.status(200)
            .header("content-type", "application/json")
            .body(
                json!({
                    "height": BLOCK_HEIGHT,
                    "chain": "regtest",
                    "inscriptions": 0,
                    "runes": runes.len()
                })
                .to_string(),
            );
    });

    for (rune_name, rune_id) in runes {
        let body = json!({
            "id": rune_id,
            "entry": {
                "spaced_rune": rune_name,
                "divisibility": 0,
                "symbol": "R"
            },
            "mintable": false
        })
        .to_string();
        for key in [*rune_name, *rune_id] {
            ord.mock(|when, then| {
                when.method(GET).path(format!("/rune/{key}"));
                then.status(200)
                    .header("content-type", "application/json")
                    .body(body.clone());
            });
        }
    }

    let make_out_val = |spec: &OrdOutputSpec| {
        json!({
            "address": spec.addr,
            "indexed": true,
            "inscriptions": [],
            "outpoint": spec.outpoint,
            "runes": spec.runes,
            "sat_ranges": [[spec.sat_start, spec.sat_start + spec.value]],
            "spent": false,
            "transaction": spec.txid,
            "value": spec.value
        })
    };

    let mut wallet_vals = Vec::with_capacity(wallet_outputs.len());
    for spec in wallet_outputs {
        let val = make_out_val(spec);
        let single_req = json!([spec.outpoint]).to_string();
        let single_resp = json!([val]).to_string();
        ord.mock(|when, then| {
            when.method(POST).path("/outputs").body(single_req);
            then.status(200)
                .header("content-type", "application/json")
                .body(single_resp);
        });
        let get_body = val.to_string();
        ord.mock(|when, then| {
            when.method(GET).path(format!("/output/{}", spec.outpoint));
            then.status(200)
                .header("content-type", "application/json")
                .body(get_body);
        });
        wallet_vals.push(val);
    }

    for spec in extra_outputs {
        let val = make_out_val(spec);
        let single_req = json!([spec.outpoint]).to_string();
        let single_resp = json!([val]).to_string();
        ord.mock(|when, then| {
            when.method(POST).path("/outputs").body(single_req);
            then.status(200)
                .header("content-type", "application/json")
                .body(single_resp);
        });
        let get_body = val.to_string();
        ord.mock(|when, then| {
            when.method(GET).path(format!("/output/{}", spec.outpoint));
            then.status(200)
                .header("content-type", "application/json")
                .body(get_body);
        });
        let extra_batch_body = json!([val]).to_string();
        let extra_outpoint = spec.outpoint.clone();
        ord.mock(|when, then| {
            when.method(POST)
                .path("/outputs")
                .body_contains(extra_outpoint);
            then.status(200)
                .header("content-type", "application/json")
                .body(extra_batch_body);
        });
    }

    ord.mock(|when, then| {
        when.method(POST).path("/outputs");
        then.status(200)
            .header("content-type", "application/json")
            .body(json!(wallet_vals).to_string());
    });
    ord.mock(|when, then| {
        when.method(POST).path("/inscriptions");
        then.status(200)
            .header("content-type", "application/json")
            .body("[]");
    });
}

fn import_regtest_wallet(
    home: &Path,
    data_dir: &Path,
    dek_hex: &str,
    esplora_url: &str,
    ord_url: &str,
) {
    let import = clean_cmd(home)
        .env("ZINC_WALLET_KEY", dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--vault-key-env",
            "ZINC_WALLET_KEY",
            "--esplora-url",
            esplora_url,
            "--ord-url",
            ord_url,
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
    assert_eq!(
        import.status.code(),
        Some(0),
        "wallet import failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&import.stdout),
        String::from_utf8_lossy(&import.stderr)
    );
}

#[test]
fn psbt_derivation_privacy_stripping_and_keep_derivation() {
    let home = unique_dir("priv-home");
    let data_dir = unique_dir("priv-data");
    fs::create_dir_all(&home).unwrap();
    let dek_hex = "d1".repeat(32);

    let secp = Secp256k1::new();
    let mnemonic = ZincMnemonic::parse(TEST_MNEMONIC).unwrap();
    let wallet = WalletBuilder::from_mnemonic(Network::Regtest, &mnemonic)
        .with_scheme(AddressScheme::Dual)
        .build()
        .unwrap();
    let pay_addr = wallet.peek_payment_address(0).unwrap().to_string();
    let tap_addr = wallet.peek_taproot_address(0).to_string();
    let pay_spk = Address::from_str(&pay_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();
    let tap_spk = Address::from_str(&tap_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();
    let tap_pub_bytes = hex::decode(wallet.get_taproot_public_key(0).unwrap()).unwrap();
    let wallet_tap_xonly = if tap_pub_bytes.len() == 33 {
        XOnlyPublicKey::from_slice(&tap_pub_bytes[1..33]).unwrap()
    } else {
        XOnlyPublicKey::from_slice(&tap_pub_bytes).unwrap()
    };

    let wallet_fp = Fingerprint::from(
        *wallet
            .companion_public_account_export(0)
            .unwrap()
            .master_fingerprint(),
    );
    let wallet_xpriv = Xpriv::new_master(Network::Regtest, &[0x2a; 32]).unwrap();
    let wallet_xpub = Xpub::from_priv(&secp, &wallet_xpriv);
    let wallet_path = DerivationPath::from_str("m/84'/1'/0'/0/0").unwrap();
    let change_pub =
        SecpPublicKey::from_secret_key(&secp, &SecretKey::from_slice(&[0x61; 32]).unwrap());

    let seller_secret = SecretKey::from_slice(&[0x77; 32]).unwrap();
    let seller_pub = SecpPublicKey::from_secret_key(&secp, &seller_secret);
    let seller_xonly = Keypair::from_secret_key(&secp, &seller_secret)
        .x_only_public_key()
        .0;
    let seller_spk = ScriptBuf::new_p2tr(&secp, seller_xonly, None);
    let seller_addr = Address::from_script(&seller_spk, Network::Regtest)
        .unwrap()
        .to_string();
    let foreign_fp = Fingerprint::from([0x11, 0x22, 0x33, 0x44]);
    let foreign_path = DerivationPath::from_str("m/86'/1'/0'/0/0").unwrap();

    // Confirmed wallet funding tx: vout 0 = 1,000,000-sat P2WPKH payment, vout 1 = 546-sat Taproot Rune carrier.
    let wallet_funding_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x41; 32]), 0),
            ..Default::default()
        }],
        output: vec![
            TxOut {
                value: Amount::from_sat(1_000_000),
                script_pubkey: pay_spk.clone(),
            },
            TxOut {
                value: Amount::from_sat(546),
                script_pubkey: tap_spk.clone(),
            },
        ],
    };
    let wallet_funding_txid = wallet_funding_tx.compute_txid();

    // Confirmed foreign seller UTXO (546 sats carrying 1,000 units of TESTRUNE 1:1).
    let seller_funding_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x42; 32]), 0),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(546),
            script_pubkey: seller_spk.clone(),
        }],
    };
    let seller_funding_txid = seller_funding_tx.compute_txid();

    let esplora = MockServer::start();
    let ord = MockServer::start();
    let _esplora_mocks = register_esplora_base(&esplora, &[&wallet_funding_tx, &seller_funding_tx]);
    register_ord_base(
        &ord,
        &[("TESTRUNE", "1:1"), ("SALERUNE", "1:2")],
        &[
            OrdOutputSpec {
                outpoint: format!("{wallet_funding_txid}:0"),
                txid: wallet_funding_txid.to_string(),
                addr: pay_addr,
                value: 1_000_000,
                sat_start: 10_000_000_001,
                runes: json!({}),
            },
            OrdOutputSpec {
                outpoint: format!("{wallet_funding_txid}:1"),
                txid: wallet_funding_txid.to_string(),
                addr: tap_addr,
                value: 546,
                sat_start: 12_000_000_001,
                runes: json!({
                    "SALERUNE": { "amount": 2_000, "divisibility": 0, "symbol": "R" }
                }),
            },
        ],
        &[OrdOutputSpec {
            outpoint: format!("{seller_funding_txid}:0"),
            txid: seller_funding_txid.to_string(),
            addr: seller_addr,
            value: 546,
            sat_start: 20_000_000_001,
            runes: json!({
                "TESTRUNE": { "amount": 1_000, "divisibility": 0, "symbol": "R" }
            }),
        }],
    );

    import_regtest_wallet(
        &home,
        &data_dir,
        &dek_hex,
        &esplora.base_url(),
        &ord.base_url(),
    );

    let foreign_sig = bitcoin::taproot::Signature {
        signature: bitcoin::secp256k1::schnorr::Signature::from_slice(&[0x55; 64]).unwrap(),
        sighash_type: TapSighashType::SinglePlusAnyoneCanPay,
    };
    let runestone_to_vout2 = bitcoin::blockdata::script::Builder::new()
        .push_opcode(bitcoin::opcodes::all::OP_RETURN)
        .push_opcode(bitcoin::opcodes::all::OP_PUSHNUM_13)
        .push_slice([22u8, 2u8])
        .into_script();

    let purchase_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![
            TxIn {
                previous_output: OutPoint::new(seller_funding_txid, 0),
                ..Default::default()
            },
            TxIn {
                previous_output: OutPoint::new(wallet_funding_txid, 0),
                ..Default::default()
            },
        ],
        output: vec![
            TxOut {
                value: Amount::from_sat(100_000),
                script_pubkey: seller_spk,
            },
            TxOut {
                value: Amount::from_sat(0),
                script_pubkey: runestone_to_vout2,
            },
            TxOut {
                value: Amount::from_sat(546),
                script_pubkey: tap_spk,
            },
            TxOut {
                value: Amount::from_sat(899_000),
                script_pubkey: pay_spk.clone(),
            },
        ],
    };
    let mut purchase_psbt = Psbt::from_unsigned_tx(purchase_tx).unwrap();
    purchase_psbt.xpub.insert(
        wallet_xpub,
        (wallet_fp, DerivationPath::from_str("m/84'/1'/0'").unwrap()),
    );
    purchase_psbt.inputs[0].witness_utxo = Some(seller_funding_tx.output[0].clone());
    purchase_psbt.inputs[0].sighash_type = Some(PsbtSighashType::from_u32(0x83));
    purchase_psbt.inputs[0].tap_key_sig = Some(foreign_sig);
    purchase_psbt.inputs[0]
        .bip32_derivation
        .insert(seller_pub, (foreign_fp, foreign_path.clone()));
    purchase_psbt.inputs[1].witness_utxo = Some(wallet_funding_tx.output[0].clone());
    purchase_psbt.outputs[3]
        .bip32_derivation
        .insert(change_pub, (wallet_fp, wallet_path));
    let purchase_b64 = B64.encode(purchase_psbt.serialize());

    // 1a. Default `psbt sign`: strips wallet derivation metadata + global xpub, preserves foreign input #0, matches psbt_sha256.
    let sign_default = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &purchase_b64,
            "--sign-inputs",
            "1",
        ])
        .output()
        .unwrap();
    assert_eq!(
        sign_default.status.code(),
        Some(0),
        "default psbt sign failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&sign_default.stdout),
        String::from_utf8_lossy(&sign_default.stderr)
    );
    let sign_default_json = parse_json(&sign_default.stdout);
    let default_bytes = B64
        .decode(sign_default_json["psbt"].as_str().unwrap().trim())
        .unwrap();
    assert_eq!(
        sign_default_json["psbt_sha256"].as_str().unwrap(),
        sha256_bytes_hex(&default_bytes),
        "psbt_sha256 must match SHA-256 of stripped PSBT bytes"
    );
    let signed_default = Psbt::deserialize(&default_bytes).unwrap();
    assert!(!signed_default.inputs[1].partial_sigs.is_empty());
    assert_eq!(
        signed_default.inputs[1].bip32_derivation,
        std::collections::BTreeMap::new()
    );
    assert_eq!(
        signed_default.inputs[1].tap_key_origins,
        std::collections::BTreeMap::new()
    );
    assert_eq!(
        signed_default.outputs[3].bip32_derivation,
        std::collections::BTreeMap::new()
    );
    assert_eq!(signed_default.xpub, std::collections::BTreeMap::new());
    assert_eq!(signed_default.inputs[0].tap_key_sig, Some(foreign_sig));
    assert_eq!(
        signed_default.inputs[0].bip32_derivation.get(&seller_pub),
        Some(&(foreign_fp, foreign_path.clone()))
    );

    // 1b. `psbt sign --keep-derivation`: preserves wallet bip32_derivation on signed input #1.
    let sign_keep = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &purchase_b64,
            "--sign-inputs",
            "1",
            "--keep-derivation",
        ])
        .output()
        .unwrap();
    assert_eq!(
        sign_keep.status.code(),
        Some(0),
        "psbt sign --keep-derivation failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&sign_keep.stdout),
        String::from_utf8_lossy(&sign_keep.stderr)
    );
    let sign_keep_json = parse_json(&sign_keep.stdout);
    let keep_bytes = B64
        .decode(sign_keep_json["psbt"].as_str().unwrap().trim())
        .unwrap();
    assert_eq!(
        sign_keep_json["psbt_sha256"].as_str().unwrap(),
        sha256_bytes_hex(&keep_bytes)
    );
    let signed_keep = Psbt::deserialize(&keep_bytes).unwrap();
    assert!(
        !signed_keep.inputs[1].bip32_derivation.is_empty(),
        "expected --keep-derivation to preserve input #1 bip32_derivation"
    );
    assert!(!signed_keep.outputs[3].bip32_derivation.is_empty());
    assert!(!signed_keep.xpub.is_empty());

    // 1c. Default `psbt sign-batch` vs `psbt sign-batch --keep-derivation`.
    let batch_json = json!([
        {
            "id": "purchase-priv",
            "psbt": purchase_b64,
            "sign_inputs": [1],
            "finalize": false
        }
    ])
    .to_string();
    let batch_default = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign-batch",
            "--batch",
            &batch_json,
        ])
        .output()
        .unwrap();
    assert_eq!(
        batch_default.status.code(),
        Some(0),
        "default psbt sign-batch failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&batch_default.stdout),
        String::from_utf8_lossy(&batch_default.stderr)
    );
    let batch_default_json = parse_json(&batch_default.stdout);
    let batch_default_bytes = B64
        .decode(
            batch_default_json["entries"][0]["psbt"]
                .as_str()
                .unwrap()
                .trim(),
        )
        .unwrap();
    assert_eq!(
        batch_default_json["entries"][0]["psbt_sha256"]
            .as_str()
            .unwrap(),
        sha256_bytes_hex(&batch_default_bytes)
    );
    let batch_default_psbt = Psbt::deserialize(&batch_default_bytes).unwrap();
    assert!(!batch_default_psbt.inputs[1].partial_sigs.is_empty());
    assert_eq!(
        batch_default_psbt.inputs[1].bip32_derivation,
        std::collections::BTreeMap::new()
    );
    assert_eq!(
        batch_default_psbt.inputs[1].tap_key_origins,
        std::collections::BTreeMap::new()
    );
    assert_eq!(
        batch_default_psbt.outputs[3].bip32_derivation,
        std::collections::BTreeMap::new()
    );
    assert_eq!(batch_default_psbt.xpub, std::collections::BTreeMap::new());
    assert_eq!(batch_default_psbt.inputs[0].tap_key_sig, Some(foreign_sig));
    assert_eq!(
        batch_default_psbt.inputs[0]
            .bip32_derivation
            .get(&seller_pub),
        Some(&(foreign_fp, foreign_path))
    );

    let batch_keep = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign-batch",
            "--batch",
            &batch_json,
            "--keep-derivation",
        ])
        .output()
        .unwrap();
    assert_eq!(
        batch_keep.status.code(),
        Some(0),
        "psbt sign-batch --keep-derivation failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&batch_keep.stdout),
        String::from_utf8_lossy(&batch_keep.stderr)
    );
    let batch_keep_json = parse_json(&batch_keep.stdout);
    let batch_keep_bytes = B64
        .decode(
            batch_keep_json["entries"][0]["psbt"]
                .as_str()
                .unwrap()
                .trim(),
        )
        .unwrap();
    let batch_keep_psbt = Psbt::deserialize(&batch_keep_bytes).unwrap();
    assert!(
        !batch_keep_psbt.inputs[1].bip32_derivation.is_empty(),
        "expected sign-batch --keep-derivation to preserve input #1 bip32_derivation"
    );

    // 1d. Default `sale authorize` vs `sale authorize --keep-derivation` (key-path 0x83 listing).
    let sale_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(wallet_funding_txid, 1),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(100_546),
            script_pubkey: pay_spk,
        }],
    };
    let tap_path = DerivationPath::from_str("m/86'/1'/0'/0/0").unwrap();
    let mut sale_psbt = Psbt::from_unsigned_tx(sale_tx).unwrap();
    sale_psbt.xpub.insert(
        wallet_xpub,
        (wallet_fp, DerivationPath::from_str("m/86'/1'/0'").unwrap()),
    );
    sale_psbt.inputs[0].witness_utxo = Some(wallet_funding_tx.output[1].clone());
    sale_psbt.inputs[0].sighash_type = Some(PsbtSighashType::from_u32(0x83));
    sale_psbt.inputs[0].tap_key_origins.insert(
        wallet_tap_xonly,
        (Vec::new(), (wallet_fp, tap_path.clone())),
    );
    sale_psbt.inputs[0]
        .bip32_derivation
        .insert(change_pub, (wallet_fp, tap_path));
    let sale_b64 = B64.encode(sale_psbt.serialize());

    let sale_default = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sale",
            "authorize",
            "--psbt",
            &sale_b64,
            "--min-proceeds-sats",
            "100000",
            "--dispose-rune",
            "1:2=2000",
            "--ack-carrier-disposal",
        ])
        .output()
        .unwrap();
    assert_eq!(
        sale_default.status.code(),
        Some(0),
        "default sale authorize failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&sale_default.stdout),
        String::from_utf8_lossy(&sale_default.stderr)
    );
    let sale_default_json = parse_json(&sale_default.stdout);
    let sale_default_bytes = B64
        .decode(sale_default_json["psbt"].as_str().unwrap().trim())
        .unwrap();
    assert_eq!(
        sale_default_json["psbt_sha256"].as_str().unwrap(),
        sha256_bytes_hex(&sale_default_bytes)
    );
    let sale_default_psbt = Psbt::deserialize(&sale_default_bytes).unwrap();
    assert_eq!(
        sale_default_psbt.inputs[0].tap_internal_key,
        Some(wallet_tap_xonly)
    );
    let sale_sig = sale_default_psbt.inputs[0]
        .tap_key_sig
        .expect("expected 0x83 tap_key_sig");
    assert_eq!(
        sale_sig.sighash_type,
        TapSighashType::SinglePlusAnyoneCanPay
    );
    assert_eq!(
        sale_default_psbt.inputs[0].bip32_derivation,
        std::collections::BTreeMap::new()
    );
    assert_eq!(
        sale_default_psbt.inputs[0].tap_key_origins,
        std::collections::BTreeMap::new()
    );
    assert_eq!(sale_default_psbt.xpub, std::collections::BTreeMap::new());

    let sale_keep = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sale",
            "authorize",
            "--psbt",
            &sale_b64,
            "--min-proceeds-sats",
            "100000",
            "--dispose-rune",
            "1:2=2000",
            "--ack-carrier-disposal",
            "--keep-derivation",
        ])
        .output()
        .unwrap();
    assert_eq!(
        sale_keep.status.code(),
        Some(0),
        "sale authorize --keep-derivation failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&sale_keep.stdout),
        String::from_utf8_lossy(&sale_keep.stderr)
    );
    let sale_keep_json = parse_json(&sale_keep.stdout);
    let sale_keep_bytes = B64
        .decode(sale_keep_json["psbt"].as_str().unwrap().trim())
        .unwrap();
    let sale_keep_psbt = Psbt::deserialize(&sale_keep_bytes).unwrap();
    assert!(sale_keep_psbt.inputs[0].tap_key_sig.is_some());
    assert!(
        !sale_keep_psbt.inputs[0].tap_key_origins.is_empty(),
        "expected sale authorize --keep-derivation to preserve tap_key_origins"
    );
    assert!(
        !sale_keep_psbt.inputs[0].bip32_derivation.is_empty(),
        "expected sale authorize --keep-derivation to preserve bip32_derivation"
    );
    assert!(!sale_keep_psbt.xpub.is_empty());

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn psbt_sign_batch_purchase_without_runestone_default_transfer_policy() {
    let home = unique_dir("rune-def-home");
    let data_dir = unique_dir("rune-def-data");
    fs::create_dir_all(&home).unwrap();
    let dek_hex = "d2".repeat(32);

    let secp = Secp256k1::new();
    let mnemonic = ZincMnemonic::parse(TEST_MNEMONIC).unwrap();
    let wallet = WalletBuilder::from_mnemonic(Network::Regtest, &mnemonic)
        .with_scheme(AddressScheme::Dual)
        .build()
        .unwrap();
    let pay_addr = wallet.peek_payment_address(0).unwrap().to_string();
    let tap_addr = wallet.peek_taproot_address(0).to_string();
    let pay_spk = Address::from_str(&pay_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();
    let tap_spk = Address::from_str(&tap_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();

    let seller_secret = SecretKey::from_slice(&[0x79; 32]).unwrap();
    let seller_xonly = Keypair::from_secret_key(&secp, &seller_secret)
        .x_only_public_key()
        .0;
    let seller_spk = ScriptBuf::new_p2tr(&secp, seller_xonly, None);
    let seller_addr = Address::from_script(&seller_spk, Network::Regtest)
        .unwrap()
        .to_string();

    let wallet_funding_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x51; 32]), 0),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(500_000),
            script_pubkey: pay_spk.clone(),
        }],
    };
    let wallet_funding_txid = wallet_funding_tx.compute_txid();

    let seller_funding_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x52; 32]), 0),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(546),
            script_pubkey: seller_spk.clone(),
        }],
    };
    let seller_funding_txid = seller_funding_tx.compute_txid();

    let esplora = MockServer::start();
    let ord = MockServer::start();
    let _esplora_mocks = register_esplora_base(&esplora, &[&wallet_funding_tx, &seller_funding_tx]);
    register_ord_base(
        &ord,
        &[("TESTRUNE", "1:1")],
        &[OrdOutputSpec {
            outpoint: format!("{wallet_funding_txid}:0"),
            txid: wallet_funding_txid.to_string(),
            addr: pay_addr,
            value: 500_000,
            sat_start: 10_000_000_001,
            runes: json!({}),
        }],
        &[OrdOutputSpec {
            outpoint: format!("{seller_funding_txid}:0"),
            txid: seller_funding_txid.to_string(),
            addr: seller_addr,
            value: 546,
            sat_start: 20_000_000_001,
            runes: json!({
                "TESTRUNE": { "amount": 1_000, "divisibility": 0, "symbol": "R" }
            }),
        }],
    );

    import_regtest_wallet(
        &home,
        &data_dir,
        &dek_hex,
        &esplora.base_url(),
        &ord.base_url(),
    );

    let foreign_sig = bitcoin::taproot::Signature {
        signature: bitcoin::secp256k1::schnorr::Signature::from_slice(&[0x66; 64]).unwrap(),
        sighash_type: TapSighashType::SinglePlusAnyoneCanPay,
    };

    // Case A: No Runestone, output 0 = buyer's own Taproot address (RuneDefaultTransfer -> allowed in strict mode).
    let tx_to_buyer = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![
            TxIn {
                previous_output: OutPoint::new(wallet_funding_txid, 0),
                ..Default::default()
            },
            TxIn {
                previous_output: OutPoint::new(seller_funding_txid, 0),
                ..Default::default()
            },
        ],
        output: vec![
            TxOut {
                value: Amount::from_sat(546),
                script_pubkey: tap_spk.clone(),
            },
            TxOut {
                value: Amount::from_sat(100_000),
                script_pubkey: seller_spk.clone(),
            },
            TxOut {
                value: Amount::from_sat(399_000),
                script_pubkey: pay_spk.clone(),
            },
        ],
    };
    let mut psbt_to_buyer = Psbt::from_unsigned_tx(tx_to_buyer).unwrap();
    psbt_to_buyer.inputs[0].witness_utxo = Some(wallet_funding_tx.output[0].clone());
    psbt_to_buyer.inputs[1].witness_utxo = Some(seller_funding_tx.output[0].clone());
    psbt_to_buyer.inputs[1].sighash_type = Some(PsbtSighashType::from_u32(0x83));
    psbt_to_buyer.inputs[1].tap_key_sig = Some(foreign_sig);
    let batch_to_buyer = json!([
        {
            "id": "no-runestone-owned",
            "psbt": B64.encode(psbt_to_buyer.serialize()),
            "sign_inputs": [0],
            "finalize": false
        }
    ])
    .to_string();

    let ok_out = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign-batch",
            "--batch",
            &batch_to_buyer,
        ])
        .output()
        .unwrap();
    assert_eq!(
        ok_out.status.code(),
        Some(0),
        "expected no-Runestone wallet-owned default transfer to succeed in strict mode: stdout={}, stderr={}",
        String::from_utf8_lossy(&ok_out.stdout),
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let ok_json = parse_json(&ok_out.stdout);
    assert_eq!(ok_json["ok"], true);
    assert_eq!(ok_json["entries"][0]["safe_to_send"], true);
    let signed_to_buyer = Psbt::deserialize(
        &B64.decode(ok_json["entries"][0]["psbt"].as_str().unwrap().trim())
            .unwrap(),
    )
    .unwrap();
    assert!(
        !signed_to_buyer.inputs[0].partial_sigs.is_empty(),
        "expected buyer payment input #0 to be signed"
    );
    assert_eq!(signed_to_buyer.inputs[1].tap_key_sig, Some(foreign_sig));

    // Case B: No Runestone, output 0 = seller/external address (RuneDefaultExternal -> blocked in strict mode with exit 14).
    let tx_to_external = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![
            TxIn {
                previous_output: OutPoint::new(wallet_funding_txid, 0),
                ..Default::default()
            },
            TxIn {
                previous_output: OutPoint::new(seller_funding_txid, 0),
                ..Default::default()
            },
        ],
        output: vec![
            TxOut {
                value: Amount::from_sat(100_000),
                script_pubkey: seller_spk,
            },
            TxOut {
                value: Amount::from_sat(546),
                script_pubkey: tap_spk,
            },
            TxOut {
                value: Amount::from_sat(399_000),
                script_pubkey: pay_spk,
            },
        ],
    };
    let mut psbt_to_external = Psbt::from_unsigned_tx(tx_to_external).unwrap();
    psbt_to_external.inputs[0].witness_utxo = Some(wallet_funding_tx.output[0].clone());
    psbt_to_external.inputs[1].witness_utxo = Some(seller_funding_tx.output[0].clone());
    psbt_to_external.inputs[1].sighash_type = Some(PsbtSighashType::from_u32(0x83));
    psbt_to_external.inputs[1].tap_key_sig = Some(foreign_sig);
    let batch_to_external = json!([
        {
            "id": "no-runestone-external",
            "psbt": B64.encode(psbt_to_external.serialize()),
            "sign_inputs": [0],
            "finalize": false
        }
    ])
    .to_string();

    let blocked_out = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign-batch",
            "--batch",
            &batch_to_external,
        ])
        .output()
        .unwrap();
    assert_err_envelope(&blocked_out, 14, "policy", "policy_blocked");

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn dry_run_persists_sync_cache_and_schema_lists_policy_subcodes() {
    let home = unique_dir("dryrun-home");
    let data_dir = unique_dir("dryrun-data");
    fs::create_dir_all(&home).unwrap();
    let dek_hex = "d3".repeat(32);

    // 1. Verify `zinc-cli --agent schema` exposes `unconfirmed_change_*` and `sale_*` codes.
    let schema_out = clean_cmd(&home)
        .args(["--agent", "schema"])
        .output()
        .unwrap();
    assert_eq!(
        schema_out.status.code(),
        Some(0),
        "schema command failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&schema_out.stdout),
        String::from_utf8_lossy(&schema_out.stderr)
    );
    let schema_json = parse_json(&schema_out.stdout);
    assert_eq!(schema_json["ok"], true);
    let error_codes = schema_json["error_codes"]
        .as_array()
        .expect("schema error_codes array");
    let policy_entry = error_codes
        .iter()
        .find(|entry| entry["variant"] == "Policy")
        .expect("Policy entry in error_codes");
    let default_code = policy_entry["default_code"].as_str().unwrap_or("");
    let description = policy_entry["description"].as_str().unwrap_or("");
    assert!(
        default_code.contains("unconfirmed_change_") && description.contains("unconfirmed_change_"),
        "schema Policy error_codes missing unconfirmed_change_* subcodes: {policy_entry}"
    );
    assert!(
        default_code.contains("sale_") && description.contains("sale_"),
        "schema Policy error_codes missing sale_* subcodes: {policy_entry}"
    );

    // 2. Verify `psbt sign --dry-run` persists BDK + sealed Ord cache without writing `--out-file`.
    let mnemonic = ZincMnemonic::parse(TEST_MNEMONIC).unwrap();
    let wallet = WalletBuilder::from_mnemonic(Network::Regtest, &mnemonic)
        .with_scheme(AddressScheme::Dual)
        .build()
        .unwrap();
    let pay_addr = wallet.peek_payment_address(0).unwrap().to_string();
    let tap_addr = wallet.peek_taproot_address(0).to_string();
    let pay_spk = Address::from_str(&pay_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();
    let tap_spk = Address::from_str(&tap_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();

    let wallet_funding_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x61; 32]), 0),
            ..Default::default()
        }],
        output: vec![
            TxOut {
                value: Amount::from_sat(300_000),
                script_pubkey: pay_spk.clone(),
            },
            TxOut {
                value: Amount::from_sat(546),
                script_pubkey: tap_spk,
            },
        ],
    };
    let wallet_funding_txid = wallet_funding_tx.compute_txid();

    let esplora = MockServer::start();
    let ord = MockServer::start();
    let esplora_mocks = register_esplora_base(&esplora, &[&wallet_funding_tx]);
    register_ord_base(
        &ord,
        &[("TESTRUNE", "1:1")],
        &[
            OrdOutputSpec {
                outpoint: format!("{wallet_funding_txid}:0"),
                txid: wallet_funding_txid.to_string(),
                addr: pay_addr,
                value: 300_000,
                sat_start: 10_000_000_001,
                runes: json!({}),
            },
            OrdOutputSpec {
                outpoint: format!("{wallet_funding_txid}:1"),
                txid: wallet_funding_txid.to_string(),
                addr: tap_addr,
                value: 546,
                sat_start: 11_000_000_001,
                runes: json!({
                    "TESTRUNE": { "amount": 500, "divisibility": 0, "symbol": "R" }
                }),
            },
        ],
        &[],
    );

    import_regtest_wallet(
        &home,
        &data_dir,
        &dek_hex,
        &esplora.base_url(),
        &ord.base_url(),
    );

    // Freshly imported profile has no persisted chain or sealed Ord cache yet.
    let info_before = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "wallet",
            "info",
        ])
        .output()
        .unwrap();
    assert_eq!(info_before.status.code(), Some(0));
    let info_before_json = parse_json(&info_before.stdout);
    assert_eq!(info_before_json["has_persistence"], false);
    assert_eq!(info_before_json["has_sealed_ord_cache"], false);

    // Build a simple self-transfer PSBT and run `psbt sign --dry-run --out-file <path>`.
    let spend_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(wallet_funding_txid, 0),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(299_500),
            script_pubkey: pay_spk,
        }],
    };
    let mut spend_psbt = Psbt::from_unsigned_tx(spend_tx).unwrap();
    spend_psbt.inputs[0].witness_utxo = Some(wallet_funding_tx.output[0].clone());
    let spend_b64 = B64.encode(spend_psbt.serialize());

    let out_file = data_dir.join("dry-run-should-not-exist.psbt");
    let dry_run = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &spend_b64,
            "--dry-run",
            "--out-file",
            out_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        dry_run.status.code(),
        Some(0),
        "psbt sign --dry-run failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&dry_run.stdout),
        String::from_utf8_lossy(&dry_run.stderr)
    );
    let dry_run_json = parse_json(&dry_run.stdout);
    assert_eq!(dry_run_json["ok"], true);
    assert_eq!(dry_run_json["dry_run"], true);
    assert!(
        !out_file.exists(),
        "psbt sign --dry-run must not write --out-file"
    );

    let info_after = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "wallet",
            "info",
        ])
        .output()
        .unwrap();
    assert_eq!(info_after.status.code(), Some(0));
    let info_after_json = parse_json(&info_after.stdout);
    assert_eq!(
        info_after_json["has_persistence"], true,
        "expected psbt sign --dry-run to persist BDK state"
    );
    assert_eq!(
        info_after_json["has_sealed_ord_cache"], true,
        "expected psbt sign --dry-run to persist sealed Ord cache"
    );

    let hits_after_dry_run: usize = esplora_mocks.iter().map(Mock::hits).sum();
    let cached_utxos = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "utxo",
            "list",
        ])
        .output()
        .unwrap();
    assert_eq!(cached_utxos.status.code(), Some(0));
    let cached_utxos_json = parse_json(&cached_utxos.stdout);
    assert_eq!(cached_utxos_json["cached"], true);
    assert_eq!(cached_utxos_json["utxos"].as_array().unwrap().len(), 2);
    let hits_after_cached: usize = esplora_mocks.iter().map(Mock::hits).sum();
    assert_eq!(
        hits_after_cached, hits_after_dry_run,
        "cached utxo list after dry-run should make 0 Esplora hits"
    );

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}
