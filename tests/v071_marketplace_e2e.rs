use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bitcoin::hashes::{sha256, Hash};
use bitcoin::key::{Keypair, Secp256k1};
use bitcoin::opcodes::all::{OP_CHECKSIG, OP_CHECKSIGADD, OP_NUMEQUAL, OP_PUSHNUM_2};
use bitcoin::psbt::{Psbt, PsbtSighashType};
use bitcoin::secp256k1::SecretKey;
use bitcoin::taproot::{LeafVersion, TaprootBuilder};
use bitcoin::{
    Address, Amount, Network, OutPoint, ScriptBuf, TapSighashType, Transaction, TxIn, TxOut, Txid,
    XOnlyPublicKey,
};
use httpmock::prelude::*;
use httpmock::Mock;
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};
use zinc_core::{AddressScheme, WalletBuilder, ZincMnemonic};

const BIN: &str = env!("CARGO_BIN_EXE_zinc-cli");
const TEST_MNEMONIC: &str =
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

fn unique_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "zinc-cli-v071-{prefix}-{}-{nanos}",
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

fn esplora_tx_json(
    tx: &Transaction,
    block_height: u32,
    block_hash: &str,
    block_time: u64,
) -> Value {
    let txid = tx.compute_txid().to_string();
    let vin: Vec<Value> = tx
        .input
        .iter()
        .map(|i| {
            json!({
                "txid": i.previous_output.txid.to_string(),
                "vout": i.previous_output.vout,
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
        "fee": 500,
        "status": {
            "confirmed": true,
            "block_height": block_height,
            "block_hash": block_hash,
            "block_time": block_time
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

fn register_esplora_base<'a>(
    esplora: &'a MockServer,
    txs: &[&Transaction],
    block_height: u32,
    block_hash: &str,
    block_time: u64,
) -> Vec<Mock<'a>> {
    let genesis_hash = "0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206";
    let mut mocks = Vec::new();

    mocks.push(esplora.mock(|when, then| {
        when.method(GET).path("/blocks/tip/hash");
        then.status(200).body(block_hash);
    }));
    mocks.push(esplora.mock(|when, then| {
        when.method(GET).path("/blocks/tip/height");
        then.status(200).body(block_height.to_string());
    }));
    mocks.push(esplora.mock(|when, then| {
        when.method(GET).path("/block-height/0");
        then.status(200).body(genesis_hash);
    }));
    mocks.push(esplora.mock(|when, then| {
        when.method(GET)
            .path(format!("/block-height/{block_height}"));
        then.status(200).body(block_hash);
    }));
    mocks.push(esplora.mock(|when, then| {
        when.method(GET).path(format!("/block/{block_hash}/status"));
        then.status(200)
            .header("content-type", "application/json")
            .body(format!(
                r#"{{"in_best_chain":true,"height":{block_height},"next_best":null}}"#
            ));
    }));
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
    mocks.push(esplora.mock(|when, then| {
        when.method(GET).path("/blocks");
        then.status(200)
            .header("content-type", "application/json")
            .body(blocks_body);
    }));
    mocks.push(esplora.mock(|when, then| {
        when.method(GET).path(format!("/blocks/{block_height}"));
        then.status(200)
            .header("content-type", "application/json")
            .body(blocks_body_clone);
    }));

    for tx in txs {
        let txid = tx.compute_txid().to_string();
        let tx_json = esplora_tx_json(tx, block_height, block_hash, block_time);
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
                        "block_height": block_height,
                        "block_hash": block_hash,
                        "block_time": block_time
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

        for (vout_idx, out) in tx.output.iter().enumerate() {
            mocks.push(esplora.mock(|when, then| {
                when.method(GET)
                    .path(format!("/tx/{txid}/outspend/{vout_idx}"));
                then.status(200)
                    .header("content-type", "application/json")
                    .body(r#"{"spent":false}"#);
            }));
            let sh = scripthash_hex(&out.script_pubkey);
            let value = out.value.to_sat();
            mocks.push(esplora.mock(|when, then| {
                when.method(GET).path(format!("/scripthash/{sh}"));
                then.status(200)
                    .header("content-type", "application/json")
                    .body(
                        json!({
                            "chain_stats": {
                                "funded_txo_count": 1,
                                "funded_txo_sum": value,
                                "spent_txo_count": 0,
                                "spent_txo_sum": 0,
                                "tx_count": 1
                            },
                            "mempool_stats": {
                                "funded_txo_count": 0,
                                "funded_txo_sum": 0,
                                "spent_txo_count": 0,
                                "spent_txo_sum": 0,
                                "tx_count": 0
                            }
                        })
                        .to_string(),
                    );
            }));
            mocks.push(esplora.mock(|when, then| {
                when.method(GET).path(format!("/scripthash/{sh}/utxo"));
                then.status(200)
                    .header("content-type", "application/json")
                    .body(
                        json!([{
                            "txid": txid,
                            "vout": vout_idx,
                            "status": {
                                "confirmed": true,
                                "block_height": block_height,
                                "block_hash": block_hash,
                                "block_time": block_time
                            },
                            "value": value
                        }])
                        .to_string(),
                    );
            }));
            mocks.push(esplora.mock(|when, then| {
                when.method(GET).path(format!("/scripthash/{sh}/txs"));
                then.status(200)
                    .header("content-type", "application/json")
                    .body(json!([tx_json]).to_string());
            }));
            mocks.push(esplora.mock(|when, then| {
                when.method(GET).path(format!("/scripthash/{sh}/txs/chain"));
                then.status(200)
                    .header("content-type", "application/json")
                    .body(json!([tx_json]).to_string());
            }));
            mocks.push(esplora.mock(|when, then| {
                when.method(GET)
                    .path(format!("/scripthash/{sh}/txs/mempool"));
                then.status(200)
                    .header("content-type", "application/json")
                    .body("[]");
            }));
        }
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
    block_height: u32,
    block_hash: &str,
    runes: &[(&str, &str)],
    wallet_outputs: &[OrdOutputSpec],
    extra_outputs: &[OrdOutputSpec],
) {
    ord.mock(|when, then| {
        when.method(GET).path("/blockheight");
        then.status(200).body(block_height.to_string());
    });
    ord.mock(|when, then| {
        when.method(GET).path("/blockhash");
        then.status(200).body(block_hash);
    });
    ord.mock(|when, then| {
        when.method(GET).path(format!("/blockhash/{block_height}"));
        then.status(200).body(block_hash);
    });
    ord.mock(|when, then| {
        when.method(GET).path("/status");
        then.status(200)
            .header("content-type", "application/json")
            .body(
                json!({
                    "height": block_height,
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
fn psbt_sign_and_sign_batch_marketplace_purchase_prevout_autofetch_and_max_sats_per_tx() {
    let home = unique_dir("mkt-home");
    let data_dir = unique_dir("mkt-data");
    fs::create_dir_all(&home).unwrap();
    let dek_hex = "a1".repeat(32);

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

    // Foreign seller keypair + another unauthorized external keypair.
    let seller_secret = SecretKey::from_slice(&[0x77; 32]).unwrap();
    let seller_xonly = Keypair::from_secret_key(&secp, &seller_secret)
        .x_only_public_key()
        .0;
    let seller_spk = ScriptBuf::new_p2tr(&secp, seller_xonly, None);
    let seller_addr = Address::from_script(&seller_spk, Network::Regtest)
        .unwrap()
        .to_string();

    let other_secret = SecretKey::from_slice(&[0x88; 32]).unwrap();
    let other_xonly = Keypair::from_secret_key(&secp, &other_secret)
        .x_only_public_key()
        .0;
    let other_spk = ScriptBuf::new_p2tr(&secp, other_xonly, None);

    // Confirmed 1,000,000-sat clean P2WPKH wallet payment UTXO.
    let wallet_funding_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x11; 32]), 0),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(1_000_000),
            script_pubkey: pay_spk.clone(),
        }],
    };
    let wallet_funding_txid = wallet_funding_tx.compute_txid();

    // Confirmed foreign seller UTXO (546 sats carrying 1,000 units of TESTRUNE 1:1).
    let seller_funding_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x12; 32]), 0),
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
    let block_height: u32 = 1;
    let block_hash = "0000000000000000000000000000000000000000000000000000000000000001";
    let block_time: u64 = 1_700_001_000;

    let _esplora_mocks = register_esplora_base(
        &esplora,
        &[&wallet_funding_tx, &seller_funding_tx],
        block_height,
        block_hash,
        block_time,
    );
    register_ord_base(
        &ord,
        block_height,
        block_hash,
        &[("TESTRUNE", "1:1")],
        &[OrdOutputSpec {
            outpoint: format!("{wallet_funding_txid}:0"),
            txid: wallet_funding_txid.to_string(),
            addr: pay_addr.clone(),
            value: 1_000_000,
            sat_start: 10_000_000_001,
            runes: json!({}),
        }],
        &[OrdOutputSpec {
            outpoint: format!("{seller_funding_txid}:0"),
            txid: seller_funding_txid.to_string(),
            addr: seller_addr.clone(),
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

    // Configure spending policy: max_sats_per_tx = 200,000 + allowed_recipients = [seller_addr].
    fs::write(
        data_dir.join("policy.json"),
        json!({
            "max_sats_per_tx": 200_000,
            "allowed_recipients": [seller_addr]
        })
        .to_string(),
    )
    .unwrap();

    let foreign_sig = bitcoin::taproot::Signature {
        signature: bitcoin::secp256k1::schnorr::Signature::from_slice(&[0x55; 64]).unwrap(),
        sighash_type: TapSighashType::SinglePlusAnyoneCanPay,
    };
    let runestone_to_vout2 = bitcoin::blockdata::script::Builder::new()
        .push_opcode(bitcoin::opcodes::all::OP_RETURN)
        .push_opcode(bitcoin::opcodes::all::OP_PUSHNUM_13)
        .push_slice([22u8, 2u8]) // pointer -> output 2 (buyer taproot[0])
        .into_script();

    // Helper: marketplace purchase PSBT spending foreign seller #0 (0x83, NO non_witness_utxo!)
    // + wallet payment #1 (1,000,000 sats), paying `seller_payout` to `recipient_spk` +
    // Runestone -> buyer taproot[0] (546 sats) + change back to wallet external payment[0].
    let build_purchase_psbt = |seller_payout: u64,
                               change_sats: u64,
                               recipient_spk: &ScriptBuf,
                               seller_witness_val: u64| {
        let tx = Transaction {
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
                    value: Amount::from_sat(seller_payout),
                    script_pubkey: recipient_spk.clone(),
                },
                TxOut {
                    value: Amount::from_sat(0),
                    script_pubkey: runestone_to_vout2.clone(),
                },
                TxOut {
                    value: Amount::from_sat(546),
                    script_pubkey: tap_spk.clone(),
                },
                TxOut {
                    value: Amount::from_sat(change_sats),
                    script_pubkey: pay_spk.clone(),
                },
            ],
        };
        let mut psbt = Psbt::from_unsigned_tx(tx).unwrap();
        // Deliberately omit `non_witness_utxo` on BOTH inputs so Esplora auto-fetch is exercised!
        psbt.inputs[0].witness_utxo = Some(TxOut {
            value: Amount::from_sat(seller_witness_val),
            script_pubkey: seller_spk.clone(),
        });
        psbt.inputs[0].sighash_type = Some(PsbtSighashType::from_u32(0x83));
        psbt.inputs[0].tap_key_sig = Some(foreign_sig);
        psbt.inputs[1].witness_utxo = Some(wallet_funding_tx.output[0].clone());
        B64.encode(psbt.serialize())
    };

    // 1. Positive: 100,000 sats to allowed seller + 546 taproot + 899,000 change back to payment[0]
    //    (fee = 1,000 sats). Strict mode `psbt sign --sign-inputs 1` auto-fetches foreign
    //    `non_witness_utxo`, ignores wallet return outputs (counts 100,000 <= 200,000 and only
    //    checks seller against allowed_recipients), and succeeds!
    let purchase_100k_b64 = build_purchase_psbt(100_000, 899_000, &seller_spk, 546);
    let sign_ok = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &purchase_100k_b64,
            "--sign-inputs",
            "1",
        ])
        .output()
        .unwrap();
    assert_eq!(
        sign_ok.status.code(),
        Some(0),
        "expected strict psbt sign on 100k marketplace purchase to succeed: stdout={}, stderr={}",
        String::from_utf8_lossy(&sign_ok.stdout),
        String::from_utf8_lossy(&sign_ok.stderr)
    );
    let sign_ok_json = parse_json(&sign_ok.stdout);
    assert_eq!(sign_ok_json["ok"], true);
    assert_eq!(sign_ok_json["safe_to_send"], true);
    let signed_single = Psbt::deserialize(
        &B64.decode(sign_ok_json["psbt"].as_str().unwrap().trim())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        signed_single.inputs[0].non_witness_utxo.as_ref(),
        Some(&seller_funding_tx),
        "expected Esplora auto-fetched non_witness_utxo on foreign input #0"
    );
    assert_eq!(signed_single.inputs[0].tap_key_sig, Some(foreign_sig));
    assert!(
        !signed_single.inputs[1].partial_sigs.is_empty(),
        "expected wallet partial signature on input #1"
    );

    // 2. Negative (`max_sats_per_tx`): 250,000 sats to seller + 749,000 change -> STILL blocked
    //    with `spending_policy_blocked` (exit 14)!
    let purchase_250k_b64 = build_purchase_psbt(250_000, 749_000, &seller_spk, 546);
    let sign_over_cap = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &purchase_250k_b64,
            "--sign-inputs",
            "1",
        ])
        .output()
        .unwrap();
    let over_cap_json =
        assert_err_envelope(&sign_over_cap, 14, "policy", "spending_policy_blocked");
    assert!(
        over_cap_json["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("250000"),
        "expected error message to cite 250000 external sats, got: {over_cap_json}"
    );

    // 3. Negative (`allowed_recipients`): 100,000 sats to an unlisted external recipient -> blocked!
    let purchase_unlisted_b64 = build_purchase_psbt(100_000, 899_000, &other_spk, 546);
    let sign_unlisted = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &purchase_unlisted_b64,
            "--sign-inputs",
            "1",
        ])
        .output()
        .unwrap();
    let unlisted_json =
        assert_err_envelope(&sign_unlisted, 14, "policy", "spending_policy_blocked");
    assert!(
        unlisted_json["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("allowed_recipients"),
        "expected allowed_recipients refusal, got: {unlisted_json}"
    );

    // 4a. Negative (tampered Esplora `/tx/{txid}/raw` returning wrong txid) -> fails closed (exit 2)!
    let tampered_esplora = MockServer::start();
    // Register tampered raw tx FIRST so it shadows the normal `/tx/{seller_funding_txid}/raw` mock.
    let wrong_raw = bitcoin::consensus::encode::serialize(&wallet_funding_tx);
    tampered_esplora.mock(|when, then| {
        when.method(GET)
            .path(format!("/tx/{seller_funding_txid}/raw"));
        then.status(200)
            .header("content-type", "application/octet-stream")
            .body(wrong_raw);
    });
    let _tampered_base = register_esplora_base(
        &tampered_esplora,
        &[&wallet_funding_tx, &seller_funding_tx],
        block_height,
        block_hash,
        block_time,
    );
    let tampered_out = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--esplora-url",
            &tampered_esplora.base_url(),
            "psbt",
            "sign",
            "--psbt",
            &purchase_100k_b64,
            "--sign-inputs",
            "1",
        ])
        .output()
        .unwrap();
    assert_err_envelope(&tampered_out, 2, "invalid", "invalid_input");

    // 4b. Negative (mismatched witness_utxo output value vs Esplora raw tx) -> fails closed (exit 2)!
    let mismatched_val_b64 = build_purchase_psbt(100_000, 899_000, &seller_spk, 999);
    let mismatch_out = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &mismatched_val_b64,
            "--sign-inputs",
            "1",
        ])
        .output()
        .unwrap();
    assert_err_envelope(&mismatch_out, 2, "invalid", "invalid_input");

    // 5. Positive (`psbt sign-batch` single foreign-input purchase WITHOUT non_witness_utxo):
    //    succeeds in strict mode (no `generic.review_required`)!
    let single_batch = json!([
        {
            "id": "purchase-1",
            "psbt": purchase_100k_b64,
            "sign_inputs": [1],
            "finalize": false
        }
    ])
    .to_string();
    let batch_single_out = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign-batch",
            "--batch",
            &single_batch,
        ])
        .output()
        .unwrap();
    assert_eq!(
        batch_single_out.status.code(),
        Some(0),
        "expected psbt sign-batch on foreign purchase to succeed: stdout={}, stderr={}",
        String::from_utf8_lossy(&batch_single_out.stdout),
        String::from_utf8_lossy(&batch_single_out.stderr)
    );
    let batch_single_json = parse_json(&batch_single_out.stdout);
    assert_eq!(batch_single_json["ok"], true);
    assert_eq!(batch_single_json["entries"][0]["safe_to_send"], true);
    let batch_signed_psbt = Psbt::deserialize(
        &B64.decode(batch_single_json["entries"][0]["psbt"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(batch_signed_psbt.inputs[0].tap_key_sig, Some(foreign_sig));
    assert!(
        !batch_signed_psbt.inputs[1].partial_sigs.is_empty(),
        "expected buyer partial signature in sign-batch output"
    );

    // 6. Positive (2-entry Satflow split + purchase batch):
    //    - Entry 0 (`split`): splits confirmed 1,000,000-sat wallet coin into 105,000 + 894,500
    //      on wallet external payment[0] (`finalize: true`).
    //    - Entry 1 (`purchase`): spends foreign seller 0x83 input (NO non_witness_utxo!) +
    //      unconfirmed split output #0 (105,000 sats, NO non_witness_utxo!), paying 100,000 to
    //      seller + Runestone -> 546 buyer taproot[0] + 4,000 return to buyer payment[0].
    let split_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(wallet_funding_txid, 0),
            ..Default::default()
        }],
        output: vec![
            TxOut {
                value: Amount::from_sat(105_000),
                script_pubkey: pay_spk.clone(),
            },
            TxOut {
                value: Amount::from_sat(894_500),
                script_pubkey: pay_spk.clone(),
            },
        ],
    };
    let split_txid = split_tx.compute_txid();
    let mut split_psbt = Psbt::from_unsigned_tx(split_tx.clone()).unwrap();
    split_psbt.inputs[0].witness_utxo = Some(wallet_funding_tx.output[0].clone());
    let split_b64 = B64.encode(split_psbt.serialize());

    let satflow_purchase_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![
            TxIn {
                previous_output: OutPoint::new(seller_funding_txid, 0),
                ..Default::default()
            },
            TxIn {
                previous_output: OutPoint::new(split_txid, 0),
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
                value: Amount::from_sat(4_000),
                script_pubkey: pay_spk,
            },
        ],
    };
    let mut satflow_purchase_psbt = Psbt::from_unsigned_tx(satflow_purchase_tx).unwrap();
    satflow_purchase_psbt.inputs[0].witness_utxo = Some(seller_funding_tx.output[0].clone());
    satflow_purchase_psbt.inputs[0].sighash_type = Some(PsbtSighashType::from_u32(0x83));
    satflow_purchase_psbt.inputs[0].tap_key_sig = Some(foreign_sig);
    satflow_purchase_psbt.inputs[1].witness_utxo = Some(split_tx.output[0].clone());
    let satflow_purchase_b64 = B64.encode(satflow_purchase_psbt.serialize());

    let satflow_batch = json!([
        { "id": "split", "psbt": split_b64, "sign_inputs": [0], "finalize": true },
        { "id": "purchase", "psbt": satflow_purchase_b64, "sign_inputs": [1], "finalize": false }
    ])
    .to_string();

    let mut batch_child = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign-batch",
            "--batch-stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    batch_child
        .stdin
        .take()
        .unwrap()
        .write_all(satflow_batch.as_bytes())
        .unwrap();
    let satflow_out = batch_child.wait_with_output().unwrap();
    assert_eq!(
        satflow_out.status.code(),
        Some(0),
        "expected Satflow split+purchase batch to succeed: stdout={}, stderr={}",
        String::from_utf8_lossy(&satflow_out.stdout),
        String::from_utf8_lossy(&satflow_out.stderr)
    );
    let satflow_json = parse_json(&satflow_out.stdout);
    assert_eq!(satflow_json["ok"], true);
    assert_eq!(satflow_json["dry_run"], false);
    let entries = satflow_json["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["id"], "split");
    assert_eq!(entries[0]["safe_to_send"], true);
    assert_eq!(entries[1]["id"], "purchase");
    assert_eq!(entries[1]["safe_to_send"], true);

    let signed_split =
        Psbt::deserialize(&B64.decode(entries[0]["psbt"].as_str().unwrap()).unwrap()).unwrap();
    assert!(
        signed_split.inputs[0].final_script_witness.is_some(),
        "expected finalized split input"
    );
    let signed_purchase =
        Psbt::deserialize(&B64.decode(entries[1]["psbt"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(signed_purchase.inputs[0].tap_key_sig, Some(foreign_sig));
    assert!(
        !signed_purchase.inputs[1].partial_sigs.is_empty(),
        "expected signed buyer input on Satflow purchase"
    );

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn utxo_list_sync_persists_state_and_avoids_rescan() {
    let home = unique_dir("sync-home");
    let data_dir = unique_dir("sync-data");
    fs::create_dir_all(&home).unwrap();
    let dek_hex = "b2".repeat(32);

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
            previous_output: OutPoint::new(Txid::from_byte_array([0x21; 32]), 0),
            ..Default::default()
        }],
        output: vec![
            TxOut {
                value: Amount::from_sat(500_000),
                script_pubkey: pay_spk,
            },
            TxOut {
                value: Amount::from_sat(546),
                script_pubkey: tap_spk,
            },
        ],
    };
    let w_txid = wallet_funding_tx.compute_txid();

    let esplora = MockServer::start();
    let ord = MockServer::start();
    let block_height: u32 = 1;
    let block_hash = "0000000000000000000000000000000000000000000000000000000000000001";
    let block_time: u64 = 1_700_001_000;

    let esplora_mocks = register_esplora_base(
        &esplora,
        &[&wallet_funding_tx],
        block_height,
        block_hash,
        block_time,
    );
    register_ord_base(
        &ord,
        block_height,
        block_hash,
        &[("SYNCRUNE", "1:1")],
        &[
            OrdOutputSpec {
                outpoint: format!("{w_txid}:0"),
                txid: w_txid.to_string(),
                addr: pay_addr,
                value: 500_000,
                sat_start: 10_000_000_001,
                runes: json!({}),
            },
            OrdOutputSpec {
                outpoint: format!("{w_txid}:1"),
                txid: w_txid.to_string(),
                addr: tap_addr,
                value: 546,
                sat_start: 11_000_000_001,
                runes: json!({
                    "SYNCRUNE": { "amount": 500, "divisibility": 0, "symbol": "R" }
                }),
            },
        ],
        &[],
    );

    let total_esplora_hits = || -> usize { esplora_mocks.iter().map(Mock::hits).sum() };

    import_regtest_wallet(
        &home,
        &data_dir,
        &dek_hex,
        &esplora.base_url(),
        &ord.base_url(),
    );

    // 1. Initial `utxo list --sync` performs a full scan and persists BDK + sealed Ord state.
    let first_sync = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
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
    assert_eq!(
        first_sync.status.code(),
        Some(0),
        "first utxo list --sync failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&first_sync.stdout),
        String::from_utf8_lossy(&first_sync.stderr)
    );
    let first_json = parse_json(&first_sync.stdout);
    assert_eq!(first_json["ok"], true);
    assert_eq!(first_json["cached"], false);
    assert_eq!(first_json["synced"], true);
    assert_eq!(first_json["utxos"].as_array().unwrap().len(), 2);
    let hits_first = total_esplora_hits();
    assert!(
        hits_first > 20,
        "expected initial full scan to make >20 Esplora requests, got {hits_first}"
    );

    // Confirm both BDK persistence and sealed Ord cache were written to the profile!
    let info = clean_cmd(&home)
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
    assert_eq!(info.status.code(), Some(0));
    let info_json = parse_json(&info.stdout);
    assert_eq!(info_json["has_persistence"], true);
    assert_eq!(info_json["has_sealed_ord_cache"], true);

    // 2. Subsequent `utxo list` (no `--sync`) returns cached UTXOs immediately with 0 Esplora hits.
    let cached_list = clean_cmd(&home)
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
    assert_eq!(
        cached_list.status.code(),
        Some(0),
        "cached utxo list failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&cached_list.stdout),
        String::from_utf8_lossy(&cached_list.stderr)
    );
    let cached_json = parse_json(&cached_list.stdout);
    assert_eq!(cached_json["ok"], true);
    assert_eq!(cached_json["cached"], true);
    assert_eq!(cached_json["synced"], false);
    assert_eq!(cached_json["utxos"].as_array().unwrap().len(), 2);
    let hits_after_cached = total_esplora_hits();
    assert_eq!(
        hits_after_cached, hits_first,
        "cached utxo list should make 0 Esplora requests"
    );

    // 3. Subsequent `utxo list --sync` runs incremental sync with significantly fewer Esplora hits.
    let second_sync = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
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
    assert_eq!(
        second_sync.status.code(),
        Some(0),
        "second utxo list --sync failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&second_sync.stdout),
        String::from_utf8_lossy(&second_sync.stderr)
    );
    let second_json = parse_json(&second_sync.stdout);
    assert_eq!(second_json["ok"], true);
    assert_eq!(second_json["cached"], false);
    assert_eq!(second_json["synced"], true);
    assert_eq!(second_json["utxos"].as_array().unwrap().len(), 2);
    let hits_second_delta = total_esplora_hits() - hits_after_cached;
    assert!(
        hits_second_delta * 2 < hits_first,
        "expected incremental sync to use <50% of initial full-scan Esplora requests (first={hits_first}, second={hits_second_delta})"
    );

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn sale_review_and_authorize_autofill_missing_tap_internal_key() {
    let home = unique_dir("sale-tik-home");
    let data_dir = unique_dir("sale-tik-data");
    fs::create_dir_all(&home).unwrap();
    let dek_hex = "c3".repeat(32);

    let secp = Secp256k1::new();
    let mnemonic = ZincMnemonic::parse(TEST_MNEMONIC).unwrap();
    let wallet = WalletBuilder::from_mnemonic(Network::Regtest, &mnemonic)
        .with_scheme(AddressScheme::Dual)
        .build()
        .unwrap();
    let pay_addr = wallet.peek_payment_address(0).unwrap().to_string();
    let tap_addr = wallet.peek_taproot_address(0).to_string();
    let tap_pub_bytes = hex::decode(wallet.get_taproot_public_key(0).unwrap()).unwrap();
    let wallet_xonly = if tap_pub_bytes.len() == 33 {
        XOnlyPublicKey::from_slice(&tap_pub_bytes[1..33]).unwrap()
    } else {
        XOnlyPublicKey::from_slice(&tap_pub_bytes).unwrap()
    };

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

    // Confirmed wallet funding tx: vout 0 clean payment, vout 1 Taproot Rune carrier (1:1, 1000).
    let wallet_funding_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x31; 32]), 0),
            ..Default::default()
        }],
        output: vec![
            TxOut {
                value: Amount::from_sat(100_000),
                script_pubkey: pay_spk.clone(),
            },
            TxOut {
                value: Amount::from_sat(546),
                script_pubkey: tap_spk,
            },
        ],
    };
    let w_txid = wallet_funding_tx.compute_txid();

    // Confirmed 2-of-2 lockbox Taproot Rune carrier (1:2, 5000).
    let marketplace_sk = SecretKey::from_slice(&[0x44; 32]).unwrap();
    let marketplace_xonly = Keypair::from_secret_key(&secp, &marketplace_sk)
        .x_only_public_key()
        .0;
    let lockbox_script = bitcoin::blockdata::script::Builder::new()
        .push_x_only_key(&wallet_xonly)
        .push_opcode(OP_CHECKSIG)
        .push_x_only_key(&marketplace_xonly)
        .push_opcode(OP_CHECKSIGADD)
        .push_opcode(OP_PUSHNUM_2)
        .push_opcode(OP_NUMEQUAL)
        .into_script();
    let lb_spend_info = TaprootBuilder::new()
        .add_leaf(0, lockbox_script.clone())
        .unwrap()
        .finalize(&secp, wallet_xonly)
        .unwrap();
    let lb_spk = ScriptBuf::new_p2tr_tweaked(lb_spend_info.output_key());
    let lb_addr = Address::from_script(&lb_spk, Network::Regtest)
        .unwrap()
        .to_string();
    let lb_cb = lb_spend_info
        .control_block(&(lockbox_script.clone(), LeafVersion::TapScript))
        .unwrap();

    let lockbox_funding_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x32; 32]), 0),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(546),
            script_pubkey: lb_spk,
        }],
    };
    let lb_txid = lockbox_funding_tx.compute_txid();

    let esplora = MockServer::start();
    let ord = MockServer::start();
    let block_height: u32 = 1;
    let block_hash = "0000000000000000000000000000000000000000000000000000000000000001";
    let block_time: u64 = 1_700_001_000;

    let _esplora_mocks = register_esplora_base(
        &esplora,
        &[&wallet_funding_tx, &lockbox_funding_tx],
        block_height,
        block_hash,
        block_time,
    );
    register_ord_base(
        &ord,
        block_height,
        block_hash,
        &[("TESTRUNE", "1:1"), ("LOCKBOXRUNE", "1:2")],
        &[
            OrdOutputSpec {
                outpoint: format!("{w_txid}:0"),
                txid: w_txid.to_string(),
                addr: pay_addr,
                value: 100_000,
                sat_start: 10_000_000_001,
                runes: json!({}),
            },
            OrdOutputSpec {
                outpoint: format!("{w_txid}:1"),
                txid: w_txid.to_string(),
                addr: tap_addr,
                value: 546,
                sat_start: 11_000_000_001,
                runes: json!({
                    "TESTRUNE": { "amount": 1_000, "divisibility": 0, "symbol": "R" }
                }),
            },
        ],
        &[OrdOutputSpec {
            outpoint: format!("{lb_txid}:0"),
            txid: lb_txid.to_string(),
            addr: lb_addr,
            value: 546,
            sat_start: 20_000_000_001,
            runes: json!({
                "LOCKBOXRUNE": { "amount": 5_000, "divisibility": 0, "symbol": "R" }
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

    // 1. Key-path 0x83 Rune listing PSBT WITHOUT `tap_internal_key`:
    let sale_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(w_txid, 1),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(100_546),
            script_pubkey: pay_spk.clone(),
        }],
    };
    let mut keypath_no_tik = Psbt::from_unsigned_tx(sale_tx).unwrap();
    keypath_no_tik.inputs[0].witness_utxo = Some(wallet_funding_tx.output[1].clone());
    keypath_no_tik.inputs[0].sighash_type = Some(PsbtSighashType::from_u32(0x83));
    assert!(
        keypath_no_tik.inputs[0].tap_internal_key.is_none(),
        "test fixture must omit tap_internal_key"
    );
    let keypath_no_tik_b64 = B64.encode(keypath_no_tik.serialize());

    // 1a. `sale review` auto-fills tap_internal_key and returns Core-verified Rune facts.
    let rev = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sale",
            "review",
            "--psbt",
            &keypath_no_tik_b64,
        ])
        .output()
        .unwrap();
    assert_eq!(
        rev.status.code(),
        Some(0),
        "sale review without tap_internal_key failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&rev.stdout),
        String::from_utf8_lossy(&rev.stderr)
    );
    let rev_json = parse_json(&rev.stdout);
    assert_eq!(rev_json["ok"], true);
    assert_eq!(rev_json["dry_run"], true);
    assert_eq!(rev_json["minimum_proceeds_sats"], 100_000);
    assert_eq!(
        rev_json["authorized_inputs"][0]["runes"][0]["rune_id"],
        "1:1"
    );
    assert_eq!(
        rev_json["authorized_inputs"][0]["runes"][0]["amount"],
        "1000"
    );

    // 1b. `sale authorize` auto-fills tap_internal_key and produces a valid 65-byte tap_key_sig ending in 0x83!
    let auth = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sale",
            "authorize",
            "--psbt",
            &keypath_no_tik_b64,
            "--min-proceeds-sats",
            "100000",
            "--dispose-rune",
            "1:1=1000",
            "--ack-carrier-disposal",
        ])
        .output()
        .unwrap();
    assert_eq!(
        auth.status.code(),
        Some(0),
        "sale authorize without tap_internal_key failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&auth.stdout),
        String::from_utf8_lossy(&auth.stderr)
    );
    let auth_json = parse_json(&auth.stdout);
    assert_eq!(auth_json["ok"], true);
    assert_eq!(auth_json["dry_run"], false);
    let signed_psbt = Psbt::deserialize(
        &B64.decode(auth_json["psbt"].as_str().unwrap().trim())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        signed_psbt.inputs[0].tap_internal_key,
        Some(wallet_xonly),
        "expected auto-filled wallet tap_internal_key"
    );
    let sig = signed_psbt.inputs[0]
        .tap_key_sig
        .expect("expected 65-byte tap_key_sig");
    assert_eq!(sig.sighash_type, TapSighashType::SinglePlusAnyoneCanPay);
    assert_eq!(sig.to_vec().len(), 65);
    assert_eq!(*sig.to_vec().last().unwrap(), 0x83);

    // 2. Key-path PSBT with a FOREIGN P2TR script and no `tap_internal_key` -> fails with exit 2
    //    and message mentioning `tap_internal_key` (never raw `authorization.missing_key`)!
    let foreign_secret = SecretKey::from_slice(&[0x99; 32]).unwrap();
    let foreign_xonly = Keypair::from_secret_key(&secp, &foreign_secret)
        .x_only_public_key()
        .0;
    let foreign_spk = ScriptBuf::new_p2tr(&secp, foreign_xonly, None);
    let mut foreign_psbt = Psbt::from_unsigned_tx(Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x39; 32]), 0),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(100_546),
            script_pubkey: pay_spk.clone(),
        }],
    })
    .unwrap();
    foreign_psbt.inputs[0].witness_utxo = Some(TxOut {
        value: Amount::from_sat(546),
        script_pubkey: foreign_spk,
    });
    foreign_psbt.inputs[0].sighash_type = Some(PsbtSighashType::from_u32(0x83));
    let foreign_b64 = B64.encode(foreign_psbt.serialize());

    let foreign_rev = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sale",
            "review",
            "--psbt",
            &foreign_b64,
        ])
        .output()
        .unwrap();
    let foreign_json = assert_err_envelope(&foreign_rev, 2, "invalid", "invalid_input");
    let foreign_msg = foreign_json["error"]["message"].as_str().unwrap_or("");
    assert!(
        foreign_msg.contains("tap_internal_key"),
        "expected tap_internal_key guidance in error message, got: {foreign_msg}"
    );
    assert!(
        !foreign_msg.contains("authorization.missing_key"),
        "must not expose raw authorization.missing_key: {foreign_msg}"
    );

    // 3. 2-of-2 script-path lockbox PSBT WITHOUT `tap_internal_key` -> NOT auto-filled; safely rejected!
    let mut lb_no_tik = Psbt::from_unsigned_tx(Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(lb_txid, 0),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(250_546),
            script_pubkey: pay_spk,
        }],
    })
    .unwrap();
    lb_no_tik.inputs[0].witness_utxo = Some(lockbox_funding_tx.output[0].clone());
    lb_no_tik.inputs[0].tap_merkle_root = lb_spend_info.merkle_root();
    lb_no_tik.inputs[0]
        .tap_scripts
        .insert(lb_cb, (lockbox_script, LeafVersion::TapScript));
    lb_no_tik.inputs[0].sighash_type = Some(PsbtSighashType::from_u32(0x83));
    let lb_no_tik_b64 = B64.encode(lb_no_tik.serialize());

    let lb_rev = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sale",
            "review",
            "--psbt",
            &lb_no_tik_b64,
        ])
        .output()
        .unwrap();
    let lb_err = assert_err_envelope(&lb_rev, 14, "policy", "sale_lockbox_unsafe");
    assert!(
        lb_err["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("tap_internal_key"),
        "expected lockbox refusal to mention tap_internal_key, got: {lb_err}"
    );

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}
