use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bitcoin::hashes::{sha256, Hash};
use bitcoin::key::{Keypair, Secp256k1, TapTweak};
use bitcoin::psbt::{Psbt, PsbtSighashType};
use bitcoin::secp256k1::{Message, SecretKey};
use bitcoin::sighash::{Prevouts, SighashCache};
use bitcoin::{
    Address, Amount, Network, OutPoint, ScriptBuf, TapSighashType, Transaction, TxIn, TxOut, Txid,
    Witness, XOnlyPublicKey,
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
use zinc_core::{AddressScheme, SignOptions, WalletBuilder, ZincMnemonic, ZincWallet};

const BIN: &str = env!("CARGO_BIN_EXE_zinc-cli");
const TEST_MNEMONIC: &str =
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const BLOCK_HEIGHT: u32 = 1;
const BLOCK_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000101";
const BLOCK_TIME: u64 = 1_700_000_100;

fn unique_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "zinc-cli-v080-{prefix}-{}-{nanos}",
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

fn init_profile(home: &Path, data_dir: &Path, esplora_url: &str, ord_url: &str) {
    let out = clean_cmd(home)
        .env("ZINC_WALLET_PASSWORD", "testpass123")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--network",
            "regtest",
            "--esplora-url",
            esplora_url,
            "--ord-url",
            ord_url,
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--scheme",
            "dual",
            "--overwrite",
        ])
        .output()
        .expect("wallet import");
    assert!(
        out.status.success(),
        "wallet import failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn test_wallet() -> ZincWallet {
    let mnemonic = ZincMnemonic::parse(TEST_MNEMONIC).expect("parse mnemonic");
    WalletBuilder::from_mnemonic(Network::Regtest, &mnemonic)
        .with_scheme(AddressScheme::Dual)
        .build()
        .expect("build test wallet")
}

fn p2tr_keypair(seed_byte: u8) -> (Keypair, Address) {
    let secp = Secp256k1::new();
    let sk = SecretKey::from_slice(&[seed_byte; 32]).expect("secret key");
    let kp = Keypair::from_secret_key(&secp, &sk);
    let (xonly, _) = XOnlyPublicKey::from_keypair(&kp);
    let addr = Address::p2tr(&secp, xonly, None, Network::Regtest);
    (kp, addr)
}

fn sign_p2tr_keypath_sig(
    kp: &Keypair,
    tx: &Transaction,
    input_idx: usize,
    prevouts: &[TxOut],
    sighash_type: TapSighashType,
) -> bitcoin::taproot::Signature {
    let secp = Secp256k1::new();
    let tweaked = kp.tap_tweak(&secp, None);
    let mut cache = SighashCache::new(tx);
    let sighash = cache
        .taproot_key_spend_signature_hash(input_idx, &Prevouts::All(prevouts), sighash_type)
        .expect("taproot key spend sighash");
    let msg = Message::from_digest_slice(sighash.as_byte_array()).expect("message");
    let sig = secp.sign_schnorr_no_aux_rand(&msg, &tweaked.to_keypair());
    bitcoin::taproot::Signature {
        signature: sig,
        sighash_type,
    }
}

/// Build an OP_RETURN Runestone script transferring `(block, tx_idx, amount)` to `output_idx`.
fn runestone_edict_script(block: u128, tx_idx: u128, amount: u128, output_idx: u128) -> ScriptBuf {
    let mut payload = Vec::new();
    // Tag::Body = 0, followed by delta-encoded (block, tx, amount, output)
    for val in [0u128, block, tx_idx, amount, output_idx] {
        let mut n = val;
        loop {
            let mut byte = (n & 0x7f) as u8;
            n >>= 7;
            if n != 0 {
                byte |= 0x80;
            }
            payload.push(byte);
            if n == 0 {
                break;
            }
        }
    }
    let push = bitcoin::script::PushBytesBuf::try_from(payload).expect("push bytes");
    bitcoin::script::Builder::new()
        .push_opcode(bitcoin::opcodes::all::OP_RETURN)
        .push_opcode(bitcoin::opcodes::all::OP_PUSHNUM_13)
        .push_slice(push)
        .into_script()
}

struct EsploraTxRecord<'a> {
    tx: &'a Transaction,
    confirmed: bool,
    spent_outputs: HashMap<u32, bool>,
}

fn esplora_tx_json(
    tx: &Transaction,
    confirmed: bool,
    prevout_map: &HashMap<OutPoint, TxOut>,
) -> Value {
    let txid = tx.compute_txid().to_string();
    let vin: Vec<Value> = tx
        .input
        .iter()
        .map(|i| {
            let (spk_hex, spk_type, val) = match prevout_map.get(&i.previous_output) {
                Some(prev) => (
                    hex::encode(prev.script_pubkey.as_bytes()),
                    if prev.script_pubkey.is_p2tr() {
                        "v1_p2tr"
                    } else {
                        "v0_p2wpkh"
                    },
                    prev.value.to_sat(),
                ),
                None => (
                    "00140000000000000000000000000000000000000000".to_string(),
                    "v0_p2wpkh",
                    2_000_000,
                ),
            };
            let witness: Vec<String> = i.witness.iter().map(hex::encode).collect();
            json!({
                "txid": i.previous_output.txid.to_string(),
                "vout": i.previous_output.vout,
                "prevout": {
                    "scriptpubkey": spk_hex,
                    "scriptpubkey_asm": "",
                    "scriptpubkey_type": spk_type,
                    "value": val
                },
                "scriptsig": hex::encode(i.script_sig.as_bytes()),
                "scriptsig_asm": "",
                "witness": witness,
                "is_coinbase": false,
                "sequence": i.sequence.to_consensus_u32()
            })
        })
        .collect();
    let vout: Vec<Value> = tx
        .output
        .iter()
        .map(|o| {
            json!({
                "scriptpubkey": hex::encode(o.script_pubkey.as_bytes()),
                "scriptpubkey_asm": "",
                "scriptpubkey_type": if o.script_pubkey.is_p2tr() {
                    "v1_p2tr"
                } else if o.script_pubkey.is_op_return() {
                    "op_return"
                } else {
                    "v0_p2wpkh"
                },
                "value": o.value.to_sat()
            })
        })
        .collect();
    let status = if confirmed {
        json!({
            "confirmed": true,
            "block_height": BLOCK_HEIGHT,
            "block_hash": BLOCK_HASH,
            "block_time": BLOCK_TIME
        })
    } else {
        json!({
            "confirmed": false
        })
    };
    json!({
        "txid": txid,
        "version": tx.version.0,
        "locktime": tx.lock_time.to_consensus_u32(),
        "vin": vin,
        "vout": vout,
        "size": bitcoin::consensus::encode::serialize(tx).len(),
        "weight": tx.weight().to_wu(),
        "fee": 500,
        "status": status
    })
}

fn register_esplora_chain<'a>(
    esplora: &'a MockServer,
    records: &[EsploraTxRecord<'_>],
) -> Vec<Mock<'a>> {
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
        "tx_count": 1,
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

    let mut prevout_map: HashMap<OutPoint, TxOut> = HashMap::new();
    let mut spent_by: HashMap<OutPoint, (Txid, usize)> = HashMap::new();
    for rec in records {
        let txid = rec.tx.compute_txid();
        for (vout, out) in rec.tx.output.iter().enumerate() {
            prevout_map.insert(OutPoint::new(txid, vout as u32), out.clone());
        }
        for (vin_idx, txin) in rec.tx.input.iter().enumerate() {
            spent_by.insert(txin.previous_output, (txid, vin_idx));
        }
    }

    // Group transactions and UTXOs per scripthash so a wallet address that both receives
    // and spends (e.g., funding -> mempool split/purchase -> change back to same address)
    // gets complete history and unspent UTXO lists.
    let mut sh_txs: HashMap<String, Vec<Value>> = HashMap::new();
    let mut sh_chain_txs: HashMap<String, Vec<Value>> = HashMap::new();
    let mut sh_mempool_txs: HashMap<String, Vec<Value>> = HashMap::new();
    let mut sh_utxos: HashMap<String, Vec<Value>> = HashMap::new();
    // (funded_count, funded_sum, spent_count, spent_sum)
    let mut sh_chain_stats: HashMap<String, (usize, u64, usize, u64)> = HashMap::new();
    let mut sh_mempool_stats: HashMap<String, (usize, u64, usize, u64)> = HashMap::new();

    for rec in records {
        let txid_typed = rec.tx.compute_txid();
        let txid = txid_typed.to_string();
        let tx_json = esplora_tx_json(rec.tx, rec.confirmed, &prevout_map);
        let raw_bytes = bitcoin::consensus::encode::serialize(rec.tx);
        let outspend_json_for = |v: u32| -> Value {
            let spent = rec.spent_outputs.get(&v).copied().unwrap_or(false);
            if spent {
                if let Some((spender_txid, spender_vin)) =
                    spent_by.get(&OutPoint::new(txid_typed, v))
                {
                    return json!({
                        "spent": true,
                        "txid": spender_txid.to_string(),
                        "vin": spender_vin
                    });
                }
            }
            json!({"spent": spent})
        };
        let outspends: Vec<Value> = (0..rec.tx.output.len())
            .map(|v| outspend_json_for(v as u32))
            .collect();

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
        let status_body = if rec.confirmed {
            json!({
                "confirmed": true,
                "block_height": BLOCK_HEIGHT,
                "block_hash": BLOCK_HASH,
                "block_time": BLOCK_TIME
            })
        } else {
            json!({ "confirmed": false })
        };
        mocks.push(esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{txid}/status"));
            then.status(200)
                .header("content-type", "application/json")
                .body(status_body.to_string());
        }));
        mocks.push(esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{txid}/outspends"));
            then.status(200)
                .header("content-type", "application/json")
                .body(json!(outspends).to_string());
        }));
        for (vout_idx, out) in rec.tx.output.iter().enumerate() {
            let spent = rec
                .spent_outputs
                .get(&(vout_idx as u32))
                .copied()
                .unwrap_or(false);
            let outspend_body = outspend_json_for(vout_idx as u32).to_string();
            mocks.push(esplora.mock(|when, then| {
                when.method(GET)
                    .path(format!("/tx/{txid}/outspend/{vout_idx}"));
                then.status(200)
                    .header("content-type", "application/json")
                    .body(outspend_body);
            }));
            if out.script_pubkey.is_op_return() {
                continue;
            }
            let sh = scripthash_hex(&out.script_pubkey);
            let entry = sh_txs.entry(sh.clone()).or_default();
            if !entry.iter().any(|v| v["txid"] == txid) {
                entry.push(tx_json.clone());
            }
            if rec.confirmed {
                let c_entry = sh_chain_txs.entry(sh.clone()).or_default();
                if !c_entry.iter().any(|v| v["txid"] == txid) {
                    c_entry.push(tx_json.clone());
                }
                let st = sh_chain_stats.entry(sh.clone()).or_default();
                st.0 += 1;
                st.1 += out.value.to_sat();
            } else {
                let m_entry = sh_mempool_txs.entry(sh.clone()).or_default();
                if !m_entry.iter().any(|v| v["txid"] == txid) {
                    m_entry.push(tx_json.clone());
                }
                let st = sh_mempool_stats.entry(sh.clone()).or_default();
                st.0 += 1;
                st.1 += out.value.to_sat();
            }
            if !spent {
                sh_utxos.entry(sh).or_default().push(json!({
                    "txid": txid,
                    "vout": vout_idx,
                    "status": status_body,
                    "value": out.value.to_sat()
                }));
            }
        }
        // Also attach tx to spent input scripthashes so BDK sees spending mempool txs!
        for txin in &rec.tx.input {
            if let Some(prev) = prevout_map.get(&txin.previous_output) {
                let sh = scripthash_hex(&prev.script_pubkey);
                let entry = sh_txs.entry(sh.clone()).or_default();
                if !entry.iter().any(|v| v["txid"] == txid) {
                    entry.push(tx_json.clone());
                }
                if rec.confirmed {
                    let c_entry = sh_chain_txs.entry(sh.clone()).or_default();
                    if !c_entry.iter().any(|v| v["txid"] == txid) {
                        c_entry.push(tx_json.clone());
                    }
                    let st = sh_chain_stats.entry(sh).or_default();
                    st.2 += 1;
                    st.3 += prev.value.to_sat();
                } else {
                    let m_entry = sh_mempool_txs.entry(sh.clone()).or_default();
                    if !m_entry.iter().any(|v| v["txid"] == txid) {
                        m_entry.push(tx_json.clone());
                    }
                    let st = sh_mempool_stats.entry(sh).or_default();
                    st.2 += 1;
                    st.3 += prev.value.to_sat();
                }
            }
        }
    }

    for (sh, txs_val) in &sh_txs {
        let chain_val = sh_chain_txs.get(sh).cloned().unwrap_or_default();
        let mempool_val = sh_mempool_txs.get(sh).cloned().unwrap_or_default();
        let utxos_val = sh_utxos.get(sh).cloned().unwrap_or_default();
        let (chain_funded_count, chain_funded_sum, chain_spent_count, chain_spent_sum) =
            sh_chain_stats.get(sh).copied().unwrap_or_default();
        let (mempool_funded_count, mempool_funded_sum, mempool_spent_count, mempool_spent_sum) =
            sh_mempool_stats.get(sh).copied().unwrap_or_default();
        let txs_body = json!(txs_val).to_string();
        let chain_body = json!(chain_val).to_string();
        let mempool_body = json!(mempool_val).to_string();
        let utxos_body = json!(utxos_val).to_string();
        let stats_body = json!({
            "chain_stats": {
                "funded_txo_count": chain_funded_count,
                "funded_txo_sum": chain_funded_sum,
                "spent_txo_count": chain_spent_count,
                "spent_txo_sum": chain_spent_sum,
                "tx_count": chain_val.len()
            },
            "mempool_stats": {
                "funded_txo_count": mempool_funded_count,
                "funded_txo_sum": mempool_funded_sum,
                "spent_txo_count": mempool_spent_count,
                "spent_txo_sum": mempool_spent_sum,
                "tx_count": mempool_val.len()
            }
        })
        .to_string();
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
                .body(mempool_body);
        }));
    }

    mocks.push(esplora.mock(|when, then| {
        when.method(GET)
            .path_matches(httpmock::Regex::new(r"^/tx/[^/]+/outspend/\d+$").unwrap());
        then.status(200)
            .header("content-type", "application/json")
            .body(r#"{"spent":false}"#);
    }));
    let batch_outspends: Vec<Vec<Value>> = records
        .iter()
        .map(|rec| {
            (0..rec.tx.output.len())
                .map(|v| {
                    let spent = rec.spent_outputs.get(&(v as u32)).copied().unwrap_or(false);
                    json!({"spent": spent})
                })
                .collect()
        })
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

struct OrdOutputSpec {
    outpoint: String,
    txid: String,
    addr: String,
    value: u64,
    sat_start: u64,
    runes: Value,
    spent: bool,
}

fn register_ord(ord: &MockServer, runes: &[(&str, &str)], outputs: &[OrdOutputSpec]) {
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
            "spent": spec.spent,
            "transaction": spec.txid,
            "value": spec.value
        })
    };

    for spec in outputs {
        let single_val = make_out_val(spec);
        let single_arr = json!([single_val.clone()]).to_string();
        let single_obj = single_val.to_string();
        let outpoint = spec.outpoint.clone();
        ord.mock(|when, then| {
            when.method(GET).path(format!("/output/{outpoint}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(single_obj);
        });
        let post_body = json!([spec.outpoint]).to_string();
        ord.mock(|when, then| {
            when.method(POST).path("/outputs").body(post_body);
            then.status(200)
                .header("content-type", "application/json")
                .body(single_arr);
        });
    }

    // Register all ordered 2-element combinations for POST /outputs so multi-root
    // unconfirmed-change ancestry resolution (e.g., buyer root + seller root) succeeds.
    for (i, a) in outputs.iter().enumerate() {
        for (j, b) in outputs.iter().enumerate() {
            if i == j {
                continue;
            }
            let req_body = json!([a.outpoint, b.outpoint]).to_string();
            let resp_body = json!([make_out_val(a), make_out_val(b)]).to_string();
            ord.mock(|when, then| {
                when.method(POST).path("/outputs").body(req_body);
                then.status(200)
                    .header("content-type", "application/json")
                    .body(resp_body);
            });
        }
    }

    ord.mock(|when, then| {
        when.method(POST).path("/inscriptions");
        then.status(200)
            .header("content-type", "application/json")
            .body("[]");
    });

    // Fallback for batch POST /outputs (e.g. during sync ordinals on unconfirmed outputs).
    ord.mock(|when, then| {
        when.method(POST).path("/outputs");
        then.status(200)
            .header("content-type", "application/json")
            .body("[]");
    });
    ord.mock(|when, then| {
        when.method(GET)
            .path_matches(httpmock::Regex::new(r"^/output/").unwrap());
        then.status(404).body("output not found");
    });
}

fn sync_helper_wallet(wallet: &mut ZincWallet, esplora_url: &str, ord_url: &str) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        wallet.sync(esplora_url).await.expect("helper wallet sync");
        let ord_client = zinc_core::ordinals::OrdClient::new(ord_url.to_string());
        let holdings = ord_client
            .reconcile_chain_holdings(wallet.ord_chain_context())
            .await
            .expect("helper ord reconcile");
        wallet
            .apply_reconciled_ord_holdings(holdings)
            .expect("helper apply ord holdings");
    });
}

/// Produce a real finalized wallet P2WPKH signature for an unsigned transaction spending
/// a wallet-owned confirmed UTXO, so the unconfirmed parent transaction has a cryptographically
/// valid witness on the mock Esplora server.
fn sign_wallet_parent_tx(
    wallet: &mut ZincWallet,
    unsigned_tx: Transaction,
    prev_tx: &Transaction,
    prev_vout: u32,
) -> Transaction {
    let mut psbt = Psbt::from_unsigned_tx(unsigned_tx).expect("parent psbt");
    psbt.inputs[0].non_witness_utxo = Some(prev_tx.clone());
    psbt.inputs[0].witness_utxo = Some(prev_tx.output[prev_vout as usize].clone());
    let psbt_b64 = B64.encode(psbt.serialize());
    let signed_b64 = wallet
        .sign_psbt(
            &psbt_b64,
            Some(SignOptions {
                sign_inputs: Some(vec![0]),
                signing_addresses: None,
                sighash: None,
                finalize: true,
            }),
        )
        .expect("sign parent wallet tx");
    let signed_psbt = Psbt::deserialize(&B64.decode(signed_b64).unwrap()).unwrap();
    signed_psbt.extract_tx().expect("extract signed parent tx")
}

#[test]
fn v080_unconfirmed_wallet_split_strict_opt_in_and_no_classification_leakage() {
    let home = unique_dir("split-home");
    let data_dir = unique_dir("split-data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&data_dir).unwrap();

    let mut helper_wallet = test_wallet();
    let payment_addr = helper_wallet.get_payment_address().unwrap();
    let (_, recipient_addr) = p2tr_keypair(0x55);

    // 1. Confirmed funding transaction: 500,000 sats to buyer's payment address.
    let funding_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(
                Txid::from_str("1111111111111111111111111111111111111111111111111111111111111111")
                    .unwrap(),
                0,
            ),
            script_sig: ScriptBuf::new(),
            sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
            witness: Witness::new(),
        }],
        output: vec![TxOut {
            value: Amount::from_sat(500_000),
            script_pubkey: payment_addr.script_pubkey(),
        }],
    };
    let funding_txid = funding_tx.compute_txid();

    // First sync helper_wallet against a quick mock with just funding_tx so it can sign split_tx.
    let helper_esplora = MockServer::start();
    let helper_ord = MockServer::start();
    let _helper_e = register_esplora_chain(
        &helper_esplora,
        &[EsploraTxRecord {
            tx: &funding_tx,
            confirmed: true,
            spent_outputs: HashMap::new(),
        }],
    );
    register_ord(
        &helper_ord,
        &[],
        &[OrdOutputSpec {
            outpoint: format!("{funding_txid}:0"),
            txid: funding_txid.to_string(),
            addr: payment_addr.to_string(),
            value: 500_000,
            sat_start: 10_000_000_001,
            runes: json!({}),
            spent: false,
        }],
    );
    sync_helper_wallet(
        &mut helper_wallet,
        &helper_esplora.base_url(),
        &helper_ord.base_url(),
    );

    // 2. Unconfirmed wallet-only split tx spending funding_tx:0 -> 200k + 299k to payment_addr.
    let split_unsigned = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(funding_txid, 0),
            script_sig: ScriptBuf::new(),
            sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
            witness: Witness::new(),
        }],
        output: vec![
            TxOut {
                value: Amount::from_sat(200_000),
                script_pubkey: payment_addr.script_pubkey(),
            },
            TxOut {
                value: Amount::from_sat(299_000),
                script_pubkey: payment_addr.script_pubkey(),
            },
        ],
    };
    let split_tx = sign_wallet_parent_tx(&mut helper_wallet, split_unsigned, &funding_tx, 0);
    let split_txid = split_tx.compute_txid();

    // 3. Spin up the live mock Esplora + Ord representing the mempool state:
    //    funding_tx:0 is confirmed & spent; split_tx is unconfirmed & unspent.
    let esplora = MockServer::start();
    let ord = MockServer::start();
    let mut funding_spent = HashMap::new();
    funding_spent.insert(0u32, true);
    let _e_mocks = register_esplora_chain(
        &esplora,
        &[
            EsploraTxRecord {
                tx: &funding_tx,
                confirmed: true,
                spent_outputs: funding_spent,
            },
            EsploraTxRecord {
                tx: &split_tx,
                confirmed: false,
                spent_outputs: HashMap::new(),
            },
        ],
    );
    register_ord(
        &ord,
        &[],
        &[OrdOutputSpec {
            outpoint: format!("{funding_txid}:0"),
            txid: funding_txid.to_string(),
            addr: payment_addr.to_string(),
            value: 500_000,
            sat_start: 10_000_000_001,
            runes: json!({}),
            spent: true,
        }],
    );

    init_profile(&home, &data_dir, &esplora.base_url(), &ord.base_url());

    // 4. Child PSBT spending the unconfirmed split output split_tx:0 -> 150k recipient + 49k change.
    let child_unsigned = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(split_txid, 0),
            script_sig: ScriptBuf::new(),
            sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
            witness: Witness::new(),
        }],
        output: vec![
            TxOut {
                value: Amount::from_sat(150_000),
                script_pubkey: recipient_addr.script_pubkey(),
            },
            TxOut {
                value: Amount::from_sat(49_000),
                script_pubkey: payment_addr.script_pubkey(),
            },
        ],
    };
    let mut child_psbt = Psbt::from_unsigned_tx(child_unsigned).unwrap();
    child_psbt.inputs[0].witness_utxo = Some(split_tx.output[0].clone());
    let child_psbt_b64 = B64.encode(child_psbt.serialize());

    // (a) Default psbt sign without --allow-unconfirmed-change MUST REFUSE (exit 14).
    let out_default = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "testpass123")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &child_psbt_b64,
        ])
        .output()
        .expect("default psbt sign");
    let err_default = assert_err_envelope(&out_default, 14, "policy", "policy_blocked");
    assert!(
        err_default["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("not classified"),
        "expected unclassified refusal, got: {err_default}"
    );

    // (b) --allow-observed-foreign-witness alone MUST REFUSE with exit 2 (invalid_input).
    let out_bad_flag = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "testpass123")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &child_psbt_b64,
            "--allow-observed-foreign-witness",
        ])
        .output()
        .expect("invalid flag combo");
    assert_err_envelope(&out_bad_flag, 2, "invalid", "invalid_input");

    // (c) --allow-unconfirmed-change --dry-run succeeds and surfaces strict proof metadata.
    let out_dry = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "testpass123")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &child_psbt_b64,
            "--allow-unconfirmed-change",
            "--dry-run",
        ])
        .output()
        .expect("dry-run psbt sign");
    let dry_json = parse_json(&out_dry.stdout);
    assert!(
        out_dry.status.success(),
        "dry-run failed: json={dry_json} stderr={}",
        String::from_utf8_lossy(&out_dry.stderr)
    );
    assert_eq!(dry_json["dry_run"], true);
    let dry_auths = dry_json["unconfirmed_change_authorizations"]
        .as_array()
        .expect("authorizations array");
    assert_eq!(dry_auths.len(), 1);
    assert_eq!(dry_auths[0]["policy"], "strict");
    assert_eq!(dry_auths[0]["observed_foreign_witness"], false);
    assert_eq!(dry_auths[0]["anchor"], format!("{split_txid}:0"));
    assert_eq!(dry_auths[0]["parent_txid"], split_txid.to_string());
    assert_eq!(
        dry_auths[0]["parent_wtxid"],
        split_tx.compute_wtxid().to_string()
    );

    // (d) --allow-unconfirmed-change signs cleanly in default strict mode!
    let out_signed = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "testpass123")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &child_psbt_b64,
            "--allow-unconfirmed-change",
            "--finalize",
        ])
        .output()
        .expect("strict unconfirmed psbt sign");
    let signed_json = parse_json(&out_signed.stdout);
    assert!(
        out_signed.status.success(),
        "strict unconfirmed sign failed: json={signed_json} stderr={}",
        String::from_utf8_lossy(&out_signed.stderr)
    );
    assert_eq!(signed_json["dry_run"], false);
    let signed_psbt_b64 = signed_json["psbt"].as_str().unwrap();
    let signed_psbt = Psbt::deserialize(&B64.decode(signed_psbt_b64).unwrap()).unwrap();
    assert!(signed_psbt.inputs[0].final_script_witness.is_some());
    let auths = signed_json["unconfirmed_change_authorizations"]
        .as_array()
        .unwrap();
    assert_eq!(auths.len(), 1);
    assert_eq!(auths[0]["policy"], "strict");
    assert_eq!(auths[0]["observed_foreign_witness"], false);

    // (e) NO CLASSIFICATION LEAKAGE: ordinary `psbt sign` without `--allow-unconfirmed-change`
    //     MUST STILL REFUSE spending `split_tx:0`!
    let out_after = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "testpass123")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &child_psbt_b64,
        ])
        .output()
        .expect("post-sign ordinary psbt sign");
    assert_err_envelope(&out_after, 14, "policy", "policy_blocked");

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn v080_unconfirmed_marketplace_purchase_change_observed_witness_sign_and_batch() {
    let home = unique_dir("mkt-home");
    let data_dir = unique_dir("mkt-data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&data_dir).unwrap();

    let mut helper_wallet = test_wallet();
    let payment_addr = helper_wallet.get_payment_address().unwrap();
    let taproot_addr = helper_wallet.peek_taproot_address(0);

    let (seller1_kp, seller1_addr) = p2tr_keypair(0x21);
    let (seller2_kp, seller2_addr) = p2tr_keypair(0x22);

    // 1. Confirmed funding transactions:
    //    - buyer_fund_tx:0 -> 500,000 sats to buyer payment
    //    - seller1_rune_tx:0 -> 546 sats to seller1 (holds 1,000 of Rune 1:1)
    //    - seller2_rune_tx:0 -> 546 sats to seller2 (holds 500 of Rune 1:1)
    let buyer_fund_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(
                Txid::from_str("2222222222222222222222222222222222222222222222222222222222222222")
                    .unwrap(),
                0,
            ),
            script_sig: ScriptBuf::new(),
            sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
            witness: Witness::new(),
        }],
        output: vec![TxOut {
            value: Amount::from_sat(500_000),
            script_pubkey: payment_addr.script_pubkey(),
        }],
    };
    let seller1_rune_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(
                Txid::from_str("3333333333333333333333333333333333333333333333333333333333333333")
                    .unwrap(),
                0,
            ),
            script_sig: ScriptBuf::new(),
            sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
            witness: Witness::new(),
        }],
        output: vec![TxOut {
            value: Amount::from_sat(546),
            script_pubkey: seller1_addr.script_pubkey(),
        }],
    };
    let seller2_rune_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(
                Txid::from_str("4444444444444444444444444444444444444444444444444444444444444444")
                    .unwrap(),
                0,
            ),
            script_sig: ScriptBuf::new(),
            sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
            witness: Witness::new(),
        }],
        output: vec![TxOut {
            value: Amount::from_sat(546),
            script_pubkey: seller2_addr.script_pubkey(),
        }],
    };
    let buyer_fund_txid = buyer_fund_tx.compute_txid();
    let seller1_txid = seller1_rune_tx.compute_txid();
    let seller2_txid = seller2_rune_tx.compute_txid();

    // Sync helper_wallet so it can sign buyer's input #1 of Purchase 1.
    let helper_esplora = MockServer::start();
    let helper_ord = MockServer::start();
    let _helper_e = register_esplora_chain(
        &helper_esplora,
        &[
            EsploraTxRecord {
                tx: &buyer_fund_tx,
                confirmed: true,
                spent_outputs: HashMap::new(),
            },
            EsploraTxRecord {
                tx: &seller1_rune_tx,
                confirmed: true,
                spent_outputs: HashMap::new(),
            },
        ],
    );
    register_ord(
        &helper_ord,
        &[("TESTRUNE", "1:1")],
        &[
            OrdOutputSpec {
                outpoint: format!("{buyer_fund_txid}:0"),
                txid: buyer_fund_txid.to_string(),
                addr: payment_addr.to_string(),
                value: 500_000,
                sat_start: 10_000_000_001,
                runes: json!({}),
                spent: false,
            },
            OrdOutputSpec {
                outpoint: format!("{seller1_txid}:0"),
                txid: seller1_txid.to_string(),
                addr: seller1_addr.to_string(),
                value: 546,
                sat_start: 20_000_000_001,
                runes: json!({"TESTRUNE": {"amount": 1000, "divisibility": 0, "symbol": "R"}}),
                spent: false,
            },
        ],
    );
    sync_helper_wallet(
        &mut helper_wallet,
        &helper_esplora.base_url(),
        &helper_ord.base_url(),
    );

    // 2. Unconfirmed Purchase 1 tx:
    //    - Input 0: seller1_rune_tx:0 (foreign P2TR key-path 0x83 witness!)
    //    - Input 1: buyer_fund_tx:0 (buyer P2WPKH witness)
    //    - Output 0: 100,000 sats to seller1 (payout)
    //    - Output 1: 546 sats to buyer taproot (Rune 1:1 lands here via Runestone)
    //    - Output 2: 398,000 sats to buyer payment (CLEAN unconfirmed change!)
    //    - Output 3: OP_RETURN Runestone (1,000 of 1:1 -> output 1)
    let p1_unsigned = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![
            TxIn {
                previous_output: OutPoint::new(seller1_txid, 0),
                script_sig: ScriptBuf::new(),
                sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Witness::new(),
            },
            TxIn {
                previous_output: OutPoint::new(buyer_fund_txid, 0),
                script_sig: ScriptBuf::new(),
                sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Witness::new(),
            },
        ],
        output: vec![
            TxOut {
                value: Amount::from_sat(100_000),
                script_pubkey: seller1_addr.script_pubkey(),
            },
            TxOut {
                value: Amount::from_sat(546),
                script_pubkey: taproot_addr.script_pubkey(),
            },
            TxOut {
                value: Amount::from_sat(398_000),
                script_pubkey: payment_addr.script_pubkey(),
            },
            TxOut {
                value: Amount::ZERO,
                script_pubkey: runestone_edict_script(1, 1, 1_000, 1),
            },
        ],
    };
    let seller1_sig = sign_p2tr_keypath_sig(
        &seller1_kp,
        &p1_unsigned,
        0,
        &[
            seller1_rune_tx.output[0].clone(),
            buyer_fund_tx.output[0].clone(),
        ],
        TapSighashType::SinglePlusAnyoneCanPay,
    );
    let mut p1_psbt = Psbt::from_unsigned_tx(p1_unsigned).unwrap();
    p1_psbt.inputs[0].non_witness_utxo = Some(seller1_rune_tx.clone());
    p1_psbt.inputs[0].witness_utxo = Some(seller1_rune_tx.output[0].clone());
    p1_psbt.inputs[0].sighash_type = Some(PsbtSighashType::from(
        TapSighashType::SinglePlusAnyoneCanPay,
    ));
    p1_psbt.inputs[0].final_script_witness = Some(Witness::from_slice(&[seller1_sig.to_vec()]));
    p1_psbt.inputs[1].non_witness_utxo = Some(buyer_fund_tx.clone());
    p1_psbt.inputs[1].witness_utxo = Some(buyer_fund_tx.output[0].clone());
    let p1_signed_b64 = helper_wallet
        .sign_psbt(
            &B64.encode(p1_psbt.serialize()),
            Some(SignOptions {
                sign_inputs: Some(vec![1]),
                signing_addresses: None,
                sighash: None,
                finalize: true,
            }),
        )
        .expect("buyer signs purchase 1 input 1");
    let purchase1_tx = Psbt::deserialize(&B64.decode(p1_signed_b64).unwrap())
        .unwrap()
        .extract_tx()
        .expect("extract purchase1_tx");
    let purchase1_txid = purchase1_tx.compute_txid();

    // 3. Mock Esplora + Ord representing mempool after Purchase 1 broadcast.
    let esplora = MockServer::start();
    let ord = MockServer::start();
    let mut spent0 = HashMap::new();
    spent0.insert(0u32, true);
    let _e_mocks = register_esplora_chain(
        &esplora,
        &[
            EsploraTxRecord {
                tx: &buyer_fund_tx,
                confirmed: true,
                spent_outputs: spent0.clone(),
            },
            EsploraTxRecord {
                tx: &seller1_rune_tx,
                confirmed: true,
                spent_outputs: spent0,
            },
            EsploraTxRecord {
                tx: &seller2_rune_tx,
                confirmed: true,
                spent_outputs: HashMap::new(),
            },
            EsploraTxRecord {
                tx: &purchase1_tx,
                confirmed: false,
                spent_outputs: HashMap::new(),
            },
        ],
    );
    register_ord(
        &ord,
        &[("TESTRUNE", "1:1")],
        &[
            OrdOutputSpec {
                outpoint: format!("{buyer_fund_txid}:0"),
                txid: buyer_fund_txid.to_string(),
                addr: payment_addr.to_string(),
                value: 500_000,
                sat_start: 10_000_000_001,
                runes: json!({}),
                spent: true,
            },
            OrdOutputSpec {
                outpoint: format!("{seller1_txid}:0"),
                txid: seller1_txid.to_string(),
                addr: seller1_addr.to_string(),
                value: 546,
                sat_start: 20_000_000_001,
                runes: json!({"TESTRUNE": {"amount": 1000, "divisibility": 0, "symbol": "R"}}),
                spent: true,
            },
            OrdOutputSpec {
                outpoint: format!("{seller2_txid}:0"),
                txid: seller2_txid.to_string(),
                addr: seller2_addr.to_string(),
                value: 546,
                sat_start: 30_000_000_001,
                runes: json!({"TESTRUNE": {"amount": 500, "divisibility": 0, "symbol": "R"}}),
                spent: false,
            },
        ],
    );

    init_profile(&home, &data_dir, &esplora.base_url(), &ord.base_url());

    // 4. Purchase 2 PSBT: spends seller2_rune_tx:0 (foreign 0x83) + purchase1_tx:2 (unconfirmed change!)
    let p2_unsigned = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![
            TxIn {
                previous_output: OutPoint::new(seller2_txid, 0),
                script_sig: ScriptBuf::new(),
                sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Witness::new(),
            },
            TxIn {
                previous_output: OutPoint::new(purchase1_txid, 2),
                script_sig: ScriptBuf::new(),
                sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Witness::new(),
            },
        ],
        output: vec![
            TxOut {
                value: Amount::from_sat(100_000),
                script_pubkey: seller2_addr.script_pubkey(),
            },
            TxOut {
                value: Amount::from_sat(546),
                script_pubkey: taproot_addr.script_pubkey(),
            },
            TxOut {
                value: Amount::from_sat(296_000),
                script_pubkey: payment_addr.script_pubkey(),
            },
            TxOut {
                value: Amount::ZERO,
                script_pubkey: runestone_edict_script(1, 1, 500, 1),
            },
        ],
    };
    let seller2_sig = sign_p2tr_keypath_sig(
        &seller2_kp,
        &p2_unsigned,
        0,
        &[
            seller2_rune_tx.output[0].clone(),
            purchase1_tx.output[2].clone(),
        ],
        TapSighashType::SinglePlusAnyoneCanPay,
    );
    let mut p2_psbt = Psbt::from_unsigned_tx(p2_unsigned).unwrap();
    p2_psbt.inputs[0].witness_utxo = Some(seller2_rune_tx.output[0].clone());
    p2_psbt.inputs[0].sighash_type = Some(PsbtSighashType::from(
        TapSighashType::SinglePlusAnyoneCanPay,
    ));
    p2_psbt.inputs[0].tap_key_sig = Some(seller2_sig);
    p2_psbt.inputs[1].witness_utxo = Some(purchase1_tx.output[2].clone());
    let p2_psbt_b64 = B64.encode(p2_psbt.serialize());

    // (a) Strict `--allow-unconfirmed-change` ALONE MUST REFUSE foreign P2TR key-path ancestor
    //     with exit 14 and `unconfirmed_change_envelope_capable`!
    let out_strict = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "testpass123")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &p2_psbt_b64,
            "--sign-inputs",
            "1",
            "--allow-unconfirmed-change",
        ])
        .output()
        .expect("strict refusal on foreign p2tr ancestor");
    let strict_err = assert_err_envelope(
        &out_strict,
        14,
        "policy",
        "unconfirmed_change_envelope_capable",
    );
    assert!(
        strict_err["error"]["hint"]
            .as_str()
            .unwrap_or_default()
            .contains("--allow-observed-foreign-witness"),
        "expected actionable hint, got: {strict_err}"
    );

    // (b) `--allow-unconfirmed-change --allow-observed-foreign-witness` SUCCEEDS in strict mode!
    let out_obs = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "testpass123")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &p2_psbt_b64,
            "--sign-inputs",
            "1",
            "--allow-unconfirmed-change",
            "--allow-observed-foreign-witness",
        ])
        .output()
        .expect("observed-witness psbt sign");
    let obs_json = parse_json(&out_obs.stdout);
    assert!(
        out_obs.status.success(),
        "observed-witness psbt sign failed: json={obs_json} stderr={}",
        String::from_utf8_lossy(&out_obs.stderr)
    );
    let signed_p2 =
        Psbt::deserialize(&B64.decode(obs_json["psbt"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(signed_p2.inputs[0].tap_key_sig, Some(seller2_sig));
    assert!(
        !signed_p2.inputs[1].partial_sigs.is_empty(),
        "buyer input #1 must be signed"
    );
    let obs_auths = obs_json["unconfirmed_change_authorizations"]
        .as_array()
        .unwrap();
    assert_eq!(obs_auths.len(), 1);
    assert_eq!(obs_auths[0]["policy"], "observed_foreign_witness");
    assert_eq!(obs_auths[0]["used_observed_taproot_keypath"], true);
    assert_eq!(obs_auths[0]["observed_foreign_witness"], true);
    assert_eq!(obs_auths[0]["anchor"], format!("{purchase1_txid}:2"));
    assert_eq!(
        obs_auths[0]["parent_wtxid"],
        purchase1_tx.compute_wtxid().to_string()
    );

    // (c) `psbt sign-batch` with `--allow-unconfirmed-change --allow-observed-foreign-witness`
    //     ALSO signs Purchase 2 atomically in strict mode with foreign seller review + unconfirmed change!
    let batch_json = json!({
        "entries": [{
            "id": "purchase-2",
            "psbt": p2_psbt_b64,
            "sign_inputs": [1],
            "finalize": false
        }]
    })
    .to_string();
    let out_batch = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "testpass123")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign-batch",
            "--batch",
            &batch_json,
            "--allow-unconfirmed-change",
            "--allow-observed-foreign-witness",
        ])
        .output()
        .expect("observed-witness psbt sign-batch");
    let batch_out = parse_json(&out_batch.stdout);
    assert!(
        out_batch.status.success(),
        "observed-witness psbt sign-batch failed: json={batch_out} stderr={}",
        String::from_utf8_lossy(&out_batch.stderr)
    );
    let batch_entries = batch_out["entries"].as_array().unwrap();
    assert_eq!(batch_entries.len(), 1);
    assert_eq!(batch_entries[0]["id"], "purchase-2");
    let batch_signed_p2 = Psbt::deserialize(
        &B64.decode(batch_entries[0]["psbt"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    assert!(!batch_signed_p2.inputs[1].partial_sigs.is_empty());
    let batch_auths = batch_out["unconfirmed_change_authorizations"]
        .as_array()
        .unwrap();
    assert_eq!(batch_auths.len(), 1);
    assert_eq!(batch_auths[0]["entry_id"], "purchase-2");
    assert_eq!(batch_auths[0]["policy"], "observed_foreign_witness");
    assert_eq!(batch_auths[0]["observed_foreign_witness"], true);

    // (d) NO CLASSIFICATION LEAKAGE: ordinary `psbt sign` without the flag STILL REFUSES!
    let out_plain = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "testpass123")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &p2_psbt_b64,
            "--sign-inputs",
            "1",
        ])
        .output()
        .expect("ordinary psbt sign must still refuse");
    assert_err_envelope(&out_plain, 14, "policy", "policy_blocked");

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn v080_unconfirmed_change_refuses_when_rune_routes_into_change_output() {
    let home = unique_dir("rune-route-home");
    let data_dir = unique_dir("rune-route-data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&data_dir).unwrap();

    let mut helper_wallet = test_wallet();
    let payment_addr = helper_wallet.get_payment_address().unwrap();
    let taproot_addr = helper_wallet.peek_taproot_address(0);
    let (seller_kp, seller_addr) = p2tr_keypair(0x31);
    let (_, dest_addr) = p2tr_keypair(0x32);

    let buyer_fund_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(
                Txid::from_str("5555555555555555555555555555555555555555555555555555555555555555")
                    .unwrap(),
                0,
            ),
            script_sig: ScriptBuf::new(),
            sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
            witness: Witness::new(),
        }],
        output: vec![TxOut {
            value: Amount::from_sat(500_000),
            script_pubkey: payment_addr.script_pubkey(),
        }],
    };
    let seller_rune_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(
                Txid::from_str("6666666666666666666666666666666666666666666666666666666666666666")
                    .unwrap(),
                0,
            ),
            script_sig: ScriptBuf::new(),
            sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
            witness: Witness::new(),
        }],
        output: vec![TxOut {
            value: Amount::from_sat(546),
            script_pubkey: seller_addr.script_pubkey(),
        }],
    };
    let buyer_fund_txid = buyer_fund_tx.compute_txid();
    let seller_txid = seller_rune_tx.compute_txid();

    // Sync helper wallet to sign parent tx.
    let helper_esplora = MockServer::start();
    let helper_ord = MockServer::start();
    let _helper_e = register_esplora_chain(
        &helper_esplora,
        &[
            EsploraTxRecord {
                tx: &buyer_fund_tx,
                confirmed: true,
                spent_outputs: HashMap::new(),
            },
            EsploraTxRecord {
                tx: &seller_rune_tx,
                confirmed: true,
                spent_outputs: HashMap::new(),
            },
        ],
    );
    register_ord(
        &helper_ord,
        &[("TESTRUNE", "1:1")],
        &[
            OrdOutputSpec {
                outpoint: format!("{buyer_fund_txid}:0"),
                txid: buyer_fund_txid.to_string(),
                addr: payment_addr.to_string(),
                value: 500_000,
                sat_start: 10_000_000_001,
                runes: json!({}),
                spent: false,
            },
            OrdOutputSpec {
                outpoint: format!("{seller_txid}:0"),
                txid: seller_txid.to_string(),
                addr: seller_addr.to_string(),
                value: 546,
                sat_start: 20_000_000_001,
                runes: json!({"TESTRUNE": {"amount": 1000, "divisibility": 0, "symbol": "R"}}),
                spent: false,
            },
        ],
    );
    sync_helper_wallet(
        &mut helper_wallet,
        &helper_esplora.base_url(),
        &helper_ord.base_url(),
    );

    // Malicious/misrouted unconfirmed parent tx: Runestone sends 1,000 of 1:1 INTO output 2
    // (the buyer's payment change output)!
    let bad_parent_unsigned = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![
            TxIn {
                previous_output: OutPoint::new(seller_txid, 0),
                script_sig: ScriptBuf::new(),
                sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Witness::new(),
            },
            TxIn {
                previous_output: OutPoint::new(buyer_fund_txid, 0),
                script_sig: ScriptBuf::new(),
                sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Witness::new(),
            },
        ],
        output: vec![
            TxOut {
                value: Amount::from_sat(100_000),
                script_pubkey: seller_addr.script_pubkey(),
            },
            TxOut {
                value: Amount::from_sat(546),
                script_pubkey: taproot_addr.script_pubkey(),
            },
            TxOut {
                value: Amount::from_sat(398_000),
                script_pubkey: payment_addr.script_pubkey(),
            },
            TxOut {
                value: Amount::ZERO,
                script_pubkey: runestone_edict_script(1, 1, 1_000, 2),
            },
        ],
    };
    let seller_sig = sign_p2tr_keypath_sig(
        &seller_kp,
        &bad_parent_unsigned,
        0,
        &[
            seller_rune_tx.output[0].clone(),
            buyer_fund_tx.output[0].clone(),
        ],
        TapSighashType::SinglePlusAnyoneCanPay,
    );
    let mut bad_psbt = Psbt::from_unsigned_tx(bad_parent_unsigned).unwrap();
    bad_psbt.inputs[0].non_witness_utxo = Some(seller_rune_tx.clone());
    bad_psbt.inputs[0].witness_utxo = Some(seller_rune_tx.output[0].clone());
    bad_psbt.inputs[0].sighash_type = Some(PsbtSighashType::from(
        TapSighashType::SinglePlusAnyoneCanPay,
    ));
    bad_psbt.inputs[0].final_script_witness = Some(Witness::from_slice(&[seller_sig.to_vec()]));
    bad_psbt.inputs[1].non_witness_utxo = Some(buyer_fund_tx.clone());
    bad_psbt.inputs[1].witness_utxo = Some(buyer_fund_tx.output[0].clone());
    let bad_signed = helper_wallet
        .sign_psbt(
            &B64.encode(bad_psbt.serialize()),
            Some(SignOptions {
                sign_inputs: Some(vec![1]),
                signing_addresses: None,
                sighash: None,
                finalize: true,
            }),
        )
        .unwrap();
    let bad_parent_tx = Psbt::deserialize(&B64.decode(bad_signed).unwrap())
        .unwrap()
        .extract_tx()
        .unwrap();
    let bad_parent_txid = bad_parent_tx.compute_txid();

    let esplora = MockServer::start();
    let ord = MockServer::start();
    let mut spent0 = HashMap::new();
    spent0.insert(0u32, true);
    let _e_mocks = register_esplora_chain(
        &esplora,
        &[
            EsploraTxRecord {
                tx: &buyer_fund_tx,
                confirmed: true,
                spent_outputs: spent0.clone(),
            },
            EsploraTxRecord {
                tx: &seller_rune_tx,
                confirmed: true,
                spent_outputs: spent0,
            },
            EsploraTxRecord {
                tx: &bad_parent_tx,
                confirmed: false,
                spent_outputs: HashMap::new(),
            },
        ],
    );
    register_ord(
        &ord,
        &[("TESTRUNE", "1:1")],
        &[
            OrdOutputSpec {
                outpoint: format!("{buyer_fund_txid}:0"),
                txid: buyer_fund_txid.to_string(),
                addr: payment_addr.to_string(),
                value: 500_000,
                sat_start: 10_000_000_001,
                runes: json!({}),
                spent: true,
            },
            OrdOutputSpec {
                outpoint: format!("{seller_txid}:0"),
                txid: seller_txid.to_string(),
                addr: seller_addr.to_string(),
                value: 546,
                sat_start: 20_000_000_001,
                runes: json!({"TESTRUNE": {"amount": 1000, "divisibility": 0, "symbol": "R"}}),
                spent: true,
            },
        ],
    );

    init_profile(&home, &data_dir, &esplora.base_url(), &ord.base_url());

    // Attempt to spend bad_parent_tx:2 (which actually holds the Rune!) even with BOTH flags.
    let child_unsigned = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(bad_parent_txid, 2),
            script_sig: ScriptBuf::new(),
            sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
            witness: Witness::new(),
        }],
        output: vec![TxOut {
            value: Amount::from_sat(397_000),
            script_pubkey: dest_addr.script_pubkey(),
        }],
    };
    let mut child_psbt = Psbt::from_unsigned_tx(child_unsigned).unwrap();
    child_psbt.inputs[0].witness_utxo = Some(bad_parent_tx.output[2].clone());
    let child_b64 = B64.encode(child_psbt.serialize());

    let out = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "testpass123")
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &child_b64,
            "--allow-unconfirmed-change",
            "--allow-observed-foreign-witness",
        ])
        .output()
        .expect("rune-routed change refusal");
    assert_err_envelope(&out, 14, "policy", "unconfirmed_change_rune_route");

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}
