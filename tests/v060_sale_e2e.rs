use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bitcoin::hashes::{sha256, Hash};
use bitcoin::key::{Keypair, Secp256k1};
use bitcoin::opcodes::all::{OP_CHECKSIG, OP_CHECKSIGADD, OP_NUMEQUAL, OP_PUSHNUM_2};
use bitcoin::psbt::{Psbt, PsbtSighashType};
use bitcoin::secp256k1::SecretKey;
use bitcoin::taproot::{LeafVersion, TapLeafHash, TaprootBuilder};
use bitcoin::{
    Address, Amount, Network, OutPoint, ScriptBuf, TapSighashType, Transaction, TxIn, TxOut, Txid,
    XOnlyPublicKey,
};
use httpmock::prelude::*;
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
        "zinc-cli-v060-{prefix}-{}-{nanos}",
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
                    "value": 500_000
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

fn mock_rune_and_lockbox_backends(
    wallet_funding_tx: &Transaction,
    lockbox_funding_tx: Option<&Transaction>,
    rune_name: &str,
    rune_id: &str,
    wallet_rune_amount: u64,
    lockbox_rune_amount: u64,
    inscribed_vout: Option<u32>,
) -> (MockServer, MockServer) {
    mock_asset_backends(
        wallet_funding_tx,
        lockbox_funding_tx,
        (rune_name, rune_id, wallet_rune_amount, 0),
        lockbox_rune_amount,
        inscribed_vout,
        false,
    )
}

fn mock_asset_backends(
    wallet_funding_tx: &Transaction,
    lockbox_funding_tx: Option<&Transaction>,
    (rune_name, rune_id, wallet_rune_amount, divisibility): (&str, &str, u64, u8),
    lockbox_rune_amount: u64,
    inscribed_vout: Option<u32>,
    second_rune: bool,
) -> (MockServer, MockServer) {
    let esplora = MockServer::start();
    let ord = MockServer::start();

    let genesis_hash = "0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206";
    let block_height: u32 = 1;
    let block_hash = "0000000000000000000000000000000000000000000000000000000000000001";
    let block_time: u64 = 1_700_001_000;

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

    // Register every tx + output on Esplora and Ord.
    let mut all_txs: Vec<&Transaction> = vec![wallet_funding_tx];
    if let Some(ltx) = lockbox_funding_tx {
        all_txs.push(ltx);
    }

    for tx in &all_txs {
        let txid = tx.compute_txid().to_string();
        let tx_json = esplora_tx_json(tx, block_height, block_hash, block_time);
        let raw_bytes = bitcoin::consensus::encode::serialize(tx);
        let outspends: Vec<Value> = tx.output.iter().map(|_| json!({"spent": false})).collect();

        esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{txid}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(tx_json.to_string());
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{txid}/raw"));
            then.status(200)
                .header("content-type", "application/octet-stream")
                .body(raw_bytes.clone());
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{txid}/hex"));
            then.status(200).body(hex::encode(&raw_bytes));
        });
        esplora.mock(|when, then| {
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
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{txid}/outspends"));
            then.status(200)
                .header("content-type", "application/json")
                .body(json!(outspends).to_string());
        });
        for (vout_idx, out) in tx.output.iter().enumerate() {
            esplora.mock(|when, then| {
                when.method(GET)
                    .path(format!("/tx/{txid}/outspend/{vout_idx}"));
                then.status(200)
                    .header("content-type", "application/json")
                    .body(r#"{"spent":false}"#);
            });
            let sh = scripthash_hex(&out.script_pubkey);
            let value = out.value.to_sat();
            esplora.mock(|when, then| {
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
            });
            esplora.mock(|when, then| {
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
            });
            esplora.mock(|when, then| {
                when.method(GET).path(format!("/scripthash/{sh}/txs"));
                then.status(200)
                    .header("content-type", "application/json")
                    .body(json!([tx_json]).to_string());
            });
            esplora.mock(|when, then| {
                when.method(GET).path(format!("/scripthash/{sh}/txs/chain"));
                then.status(200)
                    .header("content-type", "application/json")
                    .body(json!([tx_json]).to_string());
            });
            esplora.mock(|when, then| {
                when.method(GET)
                    .path(format!("/scripthash/{sh}/txs/mempool"));
                then.status(200)
                    .header("content-type", "application/json")
                    .body("[]");
            });
        }
    }

    // Batch outspends fallback + empty scripthashes fallback on Esplora.
    esplora.mock(|when, then| {
        when.method(GET)
            .path_matches(httpmock::Regex::new(r"^/tx/[^/]+/outspend/\d+$").unwrap());
        then.status(200)
            .header("content-type", "application/json")
            .body(r#"{"spent":false}"#);
    });
    let batch_outspends: Vec<Vec<Value>> = all_txs
        .iter()
        .map(|tx| tx.output.iter().map(|_| json!({"spent": false})).collect())
        .collect();
    esplora.mock(|when, then| {
        when.method(GET).path("/txs/outspends");
        then.status(200)
            .header("content-type", "application/json")
            .body(json!(batch_outspends).to_string());
    });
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
    });

    // Ord endpoints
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
                    "inscriptions": 1,
                    "runes": 1
                })
                .to_string(),
            );
    });

    // /rune/<name_or_id>
    let rune_info_body = json!({
        "id": rune_id,
        "entry": {
            "spaced_rune": rune_name,
            "divisibility": divisibility,
            "symbol": "R"
        },
        "mintable": false
    })
    .to_string();
    for path_key in [rune_name, rune_id] {
        ord.mock(|when, then| {
            when.method(GET).path(format!("/rune/{path_key}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(rune_info_body.clone());
        });
    }
    if second_rune {
        for path_key in ["OTHER", "1:2"] {
            ord.mock(|when,then| {
                when.method(GET).path(format!("/rune/{path_key}"));
                then.status(200).header("content-type","application/json").body(
                    json!({"id":"1:2","entry":{"spaced_rune":"OTHER","divisibility":0,"symbol":"O"},"mintable":false}).to_string()
                );
            });
        }
    }
    ord.mock(|when, then| {
        when.method(GET)
            .path_matches(httpmock::Regex::new(r"^/rune/").unwrap());
        then.status(200)
            .header("content-type", "application/json")
            .body(rune_info_body.clone());
    });

    // Wallet funding tx outputs on Ord:
    // - vout 0: clean payment UTXO (no runes, no inscriptions)
    // - vout 1: Rune carrier Taproot UTXO (holds `wallet_rune_amount` of `rune_name`)
    // - vout 2 (optional): inscribed Taproot UTXO
    let mut wallet_ord_outputs: Vec<Value> = Vec::new();
    let mut all_ord_inscriptions: Vec<Value> = Vec::new();
    let w_txid = wallet_funding_tx.compute_txid().to_string();
    for (vout_idx, out) in wallet_funding_tx.output.iter().enumerate() {
        let addr = Address::from_script(&out.script_pubkey, Network::Regtest)
            .unwrap()
            .to_string();
        let outpoint = format!("{w_txid}:{vout_idx}");
        let (runes_val, ins_vec) = if vout_idx == 1 {
            let mut holdings = json!({ rune_name: { "amount": wallet_rune_amount, "divisibility": divisibility, "symbol": "R" } });
            if second_rune {
                holdings["OTHER"] = json!({"amount":2000,"divisibility":0,"symbol":"O"});
            }
            (holdings, vec![])
        } else if inscribed_vout == Some(vout_idx as u32) {
            let ins_id = format!("{w_txid}i0");
            let ins_val = json!({
                "id": ins_id,
                "number": 1,
                "address": addr,
                "satpoint": format!("{w_txid}:{vout_idx}:0"),
                "value": out.value.to_sat(),
                "content_type": "text/plain",
                "timestamp": block_time
            });
            all_ord_inscriptions.push(ins_val.clone());
            let ins_body = ins_val.to_string();
            ord.mock(|when, then| {
                when.method(GET).path(format!("/inscription/{ins_id}"));
                then.status(200)
                    .header("content-type", "application/json")
                    .body(ins_body.clone());
            });
            (json!({}), vec![ins_id])
        } else {
            (json!({}), vec![])
        };

        let out_val = json!({
            "address": addr,
            "indexed": true,
            "inscriptions": ins_vec,
            "outpoint": outpoint,
            "runes": runes_val,
            "sat_ranges": [[10_000_000_001u64 + (vout_idx as u64) * 1_000_000, 10_000_000_001u64 + (vout_idx as u64) * 1_000_000 + out.value.to_sat()]],
            "spent": false,
            "transaction": w_txid,
            "value": out.value.to_sat()
        });
        let single_batch_body = json!([out_val]).to_string();
        let single_req_body = json!([outpoint]).to_string();
        ord.mock(|when, then| {
            when.method(POST).path("/outputs").body(single_req_body);
            then.status(200)
                .header("content-type", "application/json")
                .body(single_batch_body);
        });
        wallet_ord_outputs.push(out_val.clone());
        let body = out_val.to_string();
        ord.mock(|when, then| {
            when.method(GET).path(format!("/output/{outpoint}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(body.clone());
        });
    }

    // Lockbox funding tx output (vout 0 holds `lockbox_rune_amount` of `rune_name`).
    if let Some(ltx) = lockbox_funding_tx {
        let l_txid = ltx.compute_txid().to_string();
        let out = &ltx.output[0];
        let addr = Address::from_script(&out.script_pubkey, Network::Regtest)
            .unwrap()
            .to_string();
        let outpoint = format!("{l_txid}:0");
        let out_val = json!({
            "address": addr,
            "indexed": true,
            "inscriptions": [],
            "outpoint": outpoint,
            "runes": { rune_name: { "amount": lockbox_rune_amount, "divisibility": 0, "symbol": "R" } },
            "sat_ranges": [[20_000_000_001u64, 20_000_000_001u64 + out.value.to_sat()]],
            "spent": false,
            "transaction": l_txid,
            "value": out.value.to_sat()
        });
        let body = out_val.to_string();
        ord.mock(|when, then| {
            when.method(GET).path(format!("/output/{outpoint}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(body.clone());
        });
        let lockbox_batch_body = json!([out_val]).to_string();
        ord.mock(|when, then| {
            when.method(POST)
                .path("/outputs")
                .body_matches(httpmock::Regex::new(&l_txid).unwrap());
            then.status(200)
                .header("content-type", "application/json")
                .body(lockbox_batch_body);
        });
    }

    ord.mock(|when, then| {
        when.method(POST).path("/outputs");
        then.status(200)
            .header("content-type", "application/json")
            .body(json!(wallet_ord_outputs).to_string());
    });
    ord.mock(|when, then| {
        when.method(POST).path("/inscriptions");
        then.status(200)
            .header("content-type", "application/json")
            .body(json!(all_ord_inscriptions).to_string());
    });

    (esplora, ord)
}

#[test]
fn sale_authorize_keypath_0x83_rune_listing_and_all_security_gates() {
    let home = unique_dir("sale-kp-home");
    let data_dir = unique_dir("sale-kp-data");
    fs::create_dir_all(&home).unwrap();
    let dek_hex = "d4".repeat(32);

    // Derive deterministic regtest wallet addresses + raw taproot internal x-only key.
    let mnemonic = ZincMnemonic::parse(TEST_MNEMONIC).unwrap();
    let wallet = WalletBuilder::from_mnemonic(Network::Regtest, &mnemonic)
        .with_scheme(AddressScheme::Dual)
        .build()
        .unwrap();
    let payment_addr = wallet.peek_payment_address(0).unwrap().to_string();
    let taproot_addr = wallet.peek_taproot_address(0).to_string();
    let taproot_pub_hex = wallet.get_taproot_public_key(0).unwrap();
    let taproot_pub_bytes = hex::decode(&taproot_pub_hex).unwrap();
    let taproot_xonly = if taproot_pub_bytes.len() == 33 {
        XOnlyPublicKey::from_slice(&taproot_pub_bytes[1..33]).unwrap()
    } else {
        XOnlyPublicKey::from_slice(&taproot_pub_bytes).unwrap()
    };

    let pay_spk = Address::from_str(&payment_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();
    let tap_spk = Address::from_str(&taproot_addr)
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
            // vout 0: clean payment UTXO
            TxOut {
                value: Amount::from_sat(100_000),
                script_pubkey: pay_spk.clone(),
            },
            // vout 1: Taproot Rune carrier (546 sats carrying 1000 units of 1:1)
            TxOut {
                value: Amount::from_sat(546),
                script_pubkey: tap_spk,
            },
        ],
    };

    let (esplora, ord) =
        mock_rune_and_lockbox_backends(&wallet_funding_tx, None, "TESTRUNE", "1:1", 1_000, 0, None);

    let import = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--vault-key-env",
            "ZINC_WALLET_KEY",
            "--esplora-url",
            &esplora.base_url(),
            "--ord-url",
            &ord.base_url(),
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

    // Construct 1-in, 1-out key-path 0x83 Rune listing PSBT (payout 100,546 sats -> 100,000 net proceeds).
    let sale_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(wallet_funding_tx.compute_txid(), 1),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(100_546),
            script_pubkey: pay_spk,
        }],
    };
    let mut sale_psbt = Psbt::from_unsigned_tx(sale_tx).unwrap();
    sale_psbt.inputs[0].witness_utxo = Some(wallet_funding_tx.output[1].clone());
    sale_psbt.inputs[0].tap_internal_key = Some(taproot_xonly);
    sale_psbt.inputs[0].sighash_type = Some(PsbtSighashType::from_u32(0x83));
    let sale_psbt_b64 = B64.encode(sale_psbt.serialize());

    // 1. Ordinary `psbt sign --sighash 131` MUST STILL FAIL (never weakened!):
    //    - under default `--agent` (strict mode): blocked by policy (exit 14)
    //    - even under `--policy-mode warn`: blocked by Core Security Violation (exit 2)
    let ord_sign = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &sale_psbt_b64,
            "--sighash",
            "131",
        ])
        .output()
        .unwrap();
    assert_eq!(
        ord_sign.status.code(),
        Some(14),
        "expected strict policy refusal (exit 14) on ordinary psbt sign --sighash 131: stdout={}",
        String::from_utf8_lossy(&ord_sign.stdout)
    );
    let ord_sign_warn = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--policy-mode",
            "warn",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign",
            "--psbt",
            &sale_psbt_b64,
            "--sighash",
            "131",
        ])
        .output()
        .unwrap();
    assert_eq!(
        ord_sign_warn.status.code(),
        Some(14),
        "expected Core Security Violation (exit 14) even under --policy-mode warn on ordinary psbt sign --sighash 131: stdout={}, stderr={}",
        String::from_utf8_lossy(&ord_sign_warn.stdout),
        String::from_utf8_lossy(&ord_sign_warn.stderr)
    );

    // 2. `sale review` returns Core's verified Rune facts without signing.
    let review = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sale",
            "review",
            "--psbt",
            &sale_psbt_b64,
        ])
        .output()
        .unwrap();
    assert_eq!(
        review.status.code(),
        Some(0),
        "sale review failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&review.stdout),
        String::from_utf8_lossy(&review.stderr)
    );
    let rev_json = parse_json(&review.stdout);
    assert_eq!(rev_json["dry_run"], true);
    assert_eq!(rev_json["sighash"], 131);
    assert_eq!(rev_json["carrier_value_sats"], 546);
    assert_eq!(rev_json["committed_owned_payment_sats"], 100_546);
    assert_eq!(rev_json["minimum_proceeds_sats"], 100_000);
    assert_eq!(rev_json["payment_exclusivity"], "not-established");
    assert_eq!(rev_json["future_fee_verified"], false);
    assert_eq!(rev_json["asset_destination_verified"], false);
    assert_eq!(rev_json["lockbox"]["is_script_path"], false);
    assert_eq!(
        rev_json["authorized_inputs"][0]["runes"][0]["rune_id"],
        "1:1"
    );
    assert_eq!(
        rev_json["authorized_inputs"][0]["runes"][0]["amount"],
        "1000"
    );

    // 3. Guardrail: missing `--ack-carrier-disposal` -> exit 14 (`sale_ack_required`).
    let no_ack = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sale",
            "authorize",
            "--psbt",
            &sale_psbt_b64,
            "--min-proceeds-sats",
            "100000",
            "--dispose-rune",
            "1:1=1000",
        ])
        .output()
        .unwrap();
    assert_err_envelope(&no_ack, 14, "policy", "sale_ack_required");

    // 4. Guardrail: `--min-proceeds-sats` higher than net proceeds -> exit 14 (`sale_proceeds_below_minimum`).
    let low_price = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sale",
            "authorize",
            "--psbt",
            &sale_psbt_b64,
            "--min-proceeds-sats",
            "150000",
            "--dispose-rune",
            "1:1=1000",
            "--ack-carrier-disposal",
        ])
        .output()
        .unwrap();
    assert_err_envelope(&low_price, 14, "policy", "sale_proceeds_below_minimum");

    // 5. Guardrail: undeclared/wrong Rune amount -> exit 14 (`sale_asset_mismatch`).
    let wrong_asset = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sale",
            "authorize",
            "--psbt",
            &sale_psbt_b64,
            "--min-proceeds-sats",
            "100000",
            "--dispose-rune",
            "1:1=500",
            "--ack-carrier-disposal",
        ])
        .output()
        .unwrap();
    assert_err_envelope(&wrong_asset, 14, "policy", "sale_asset_mismatch");

    // 6. Guardrail: `policy.json` with `allow_protected_assets: false` blocks sale authorize even with `--policy-mode warn`.
    fs::write(
        data_dir.join("policy.json"),
        json!({ "allow_protected_assets": false }).to_string(),
    )
    .unwrap();
    let blocked_by_protected = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--policy-mode",
            "warn",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sale",
            "authorize",
            "--psbt",
            &sale_psbt_b64,
            "--min-proceeds-sats",
            "100000",
            "--dispose-rune",
            "1:1=1000",
            "--ack-carrier-disposal",
        ])
        .output()
        .unwrap();
    assert_err_envelope(
        &blocked_by_protected,
        14,
        "policy",
        "spending_policy_blocked",
    );

    // 7. Explicit `allow_sale_authorization: true` + `min_sale_proceeds_sats: 100000` -> SUCCEEDS and returns 65-byte tap_key_sig ending in 0x83!
    fs::write(
        data_dir.join("policy.json"),
        json!({
            "allow_protected_assets": false,
            "allow_sale_authorization": true,
            "min_sale_proceeds_sats": 100_000
        })
        .to_string(),
    )
    .unwrap();
    let auth_ok = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sale",
            "authorize",
            "--psbt",
            &sale_psbt_b64,
            "--min-proceeds-sats",
            "100000",
            "--dispose-rune",
            "1:1=1000",
            "--ack-carrier-disposal",
        ])
        .output()
        .unwrap();
    assert_eq!(
        auth_ok.status.code(),
        Some(0),
        "sale authorize failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&auth_ok.stdout),
        String::from_utf8_lossy(&auth_ok.stderr)
    );
    let auth_json = parse_json(&auth_ok.stdout);
    assert_eq!(auth_json["ok"], true);
    assert_eq!(auth_json["dry_run"], false);
    assert_eq!(auth_json["minimum_proceeds_sats"], 100_000);

    let signed_bytes = B64
        .decode(auth_json["psbt"].as_str().unwrap().trim())
        .unwrap();
    let signed_psbt = Psbt::deserialize(&signed_bytes).unwrap();
    let sig = signed_psbt.inputs[0]
        .tap_key_sig
        .expect("expected 65-byte tap_key_sig");
    assert_eq!(sig.sighash_type, TapSighashType::SinglePlusAnyoneCanPay);
    assert_eq!(sig.to_vec().len(), 65);
    assert_eq!(*sig.to_vec().last().unwrap(), 0x83);

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn sale_authorize_scriptpath_2of2_lockbox_0x83_and_unsafe_lockbox_rejections() {
    let home = unique_dir("sale-lb-home");
    let data_dir = unique_dir("sale-lb-data");
    fs::create_dir_all(&home).unwrap();
    let dek_hex = "e5".repeat(32);

    let secp = Secp256k1::new();
    let mnemonic = ZincMnemonic::parse(TEST_MNEMONIC).unwrap();
    let wallet = WalletBuilder::from_mnemonic(Network::Regtest, &mnemonic)
        .with_scheme(AddressScheme::Dual)
        .build()
        .unwrap();
    let payment_addr = wallet.peek_payment_address(0).unwrap().to_string();
    let taproot_addr = wallet.peek_taproot_address(0).to_string();
    let taproot_pub_hex = wallet.get_taproot_public_key(0).unwrap();
    let taproot_pub_bytes = hex::decode(&taproot_pub_hex).unwrap();
    let seller_xonly = if taproot_pub_bytes.len() == 33 {
        XOnlyPublicKey::from_slice(&taproot_pub_bytes[1..33]).unwrap()
    } else {
        XOnlyPublicKey::from_slice(&taproot_pub_bytes).unwrap()
    };
    let marketplace_sk = SecretKey::from_slice(&[0x11; 32]).unwrap();
    let marketplace_xonly = Keypair::from_secret_key(&secp, &marketplace_sk)
        .x_only_public_key()
        .0;

    // Build 2-of-2 lockbox TapScript leaf: <seller_xonly> OP_CHECKSIG <marketplace_xonly> OP_CHECKSIGADD OP_2 OP_NUMEQUAL
    let lockbox_script = bitcoin::blockdata::script::Builder::new()
        .push_x_only_key(&seller_xonly)
        .push_opcode(OP_CHECKSIG)
        .push_x_only_key(&marketplace_xonly)
        .push_opcode(OP_CHECKSIGADD)
        .push_opcode(OP_PUSHNUM_2)
        .push_opcode(OP_NUMEQUAL)
        .into_script();

    // Safe lockbox: wallet-owned internal key + single completely disclosed 2-of-2 leaf.
    let spend_info = TaprootBuilder::new()
        .add_leaf(0, lockbox_script.clone())
        .unwrap()
        .finalize(&secp, seller_xonly)
        .unwrap();
    let lockbox_spk = ScriptBuf::new_p2tr_tweaked(spend_info.output_key());
    let control_block = spend_info
        .control_block(&(lockbox_script.clone(), LeafVersion::TapScript))
        .unwrap();
    let leaf_hash = TapLeafHash::from_script(&lockbox_script, LeafVersion::TapScript);

    let pay_spk = Address::from_str(&payment_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();
    let tap_spk = Address::from_str(&taproot_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();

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

    let lockbox_funding_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x32; 32]), 0),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(546),
            script_pubkey: lockbox_spk.clone(),
        }],
    };

    let (esplora, ord) = mock_rune_and_lockbox_backends(
        &wallet_funding_tx,
        Some(&lockbox_funding_tx),
        "LOCKBOXRUNE",
        "1:2",
        100,
        5_000,
        None,
    );

    let import = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--vault-key-env",
            "ZINC_WALLET_KEY",
            "--esplora-url",
            &esplora.base_url(),
            "--ord-url",
            &ord.base_url(),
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

    // Build safe 2-of-2 lockbox 0x83 sale PSBT (payout 250,546 sats -> 250,000 net proceeds).
    let lockbox_sale_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(lockbox_funding_tx.compute_txid(), 0),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(250_546),
            script_pubkey: pay_spk.clone(),
        }],
    };
    let mut lb_psbt = Psbt::from_unsigned_tx(lockbox_sale_tx).unwrap();
    lb_psbt.inputs[0].witness_utxo = Some(lockbox_funding_tx.output[0].clone());
    lb_psbt.inputs[0].tap_internal_key = Some(seller_xonly);
    lb_psbt.inputs[0].tap_merkle_root = spend_info.merkle_root();
    lb_psbt.inputs[0].tap_scripts.insert(
        control_block,
        (lockbox_script.clone(), LeafVersion::TapScript),
    );
    lb_psbt.inputs[0].sighash_type = Some(PsbtSighashType::from_u32(0x83));
    let lb_psbt_b64 = B64.encode(lb_psbt.serialize());

    // 1. Positive: `sale authorize` signs the 2-of-2 lockbox leaf with 65-byte tap_script_sig (0x14) ending in 0x83!
    let auth_lb = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sale",
            "authorize",
            "--psbt",
            &lb_psbt_b64,
            "--min-proceeds-sats",
            "250000",
            "--dispose-rune",
            "1:2=5000",
            "--ack-carrier-disposal",
        ])
        .output()
        .unwrap();
    assert_eq!(
        auth_lb.status.code(),
        Some(0),
        "lockbox sale authorize failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&auth_lb.stdout),
        String::from_utf8_lossy(&auth_lb.stderr)
    );
    let lb_json = parse_json(&auth_lb.stdout);
    assert_eq!(lb_json["ok"], true);
    assert_eq!(lb_json["lockbox"]["is_script_path"], true);
    assert_eq!(lb_json["lockbox"]["internal_key_owned"], true);
    assert_eq!(lb_json["lockbox"]["tree_fully_disclosed"], true);
    assert_eq!(lb_json["lockbox"]["leaf_count"], 1);
    assert_eq!(lb_json["minimum_proceeds_sats"], 250_000);

    let signed_lb = Psbt::deserialize(
        &B64.decode(lb_json["psbt"].as_str().unwrap().trim())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(signed_lb.inputs[0].tap_key_sig, None);
    let script_sig = signed_lb.inputs[0]
        .tap_script_sigs
        .get(&(seller_xonly, leaf_hash))
        .expect("expected tap_script_sig on (seller_xonly, leaf_hash)");
    assert_eq!(
        script_sig.sighash_type,
        TapSighashType::SinglePlusAnyoneCanPay
    );
    assert_eq!(script_sig.to_vec().len(), 65);
    assert_eq!(*script_sig.to_vec().last().unwrap(), 0x83);

    // 2. Negative: Non-wallet internal key (NUMS / foreign key) MUST be rejected with `sale_lockbox_unsafe`!
    let foreign_sk = SecretKey::from_slice(&[0x22; 32]).unwrap();
    let foreign_internal = Keypair::from_secret_key(&secp, &foreign_sk)
        .x_only_public_key()
        .0;
    let bad_key_info = TaprootBuilder::new()
        .add_leaf(0, lockbox_script.clone())
        .unwrap()
        .finalize(&secp, foreign_internal)
        .unwrap();
    let bad_key_spk = ScriptBuf::new_p2tr_tweaked(bad_key_info.output_key());
    let bad_key_cb = bad_key_info
        .control_block(&(lockbox_script.clone(), LeafVersion::TapScript))
        .unwrap();
    let mut bad_key_psbt = Psbt::from_unsigned_tx(Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x33; 32]), 0),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(250_546),
            script_pubkey: pay_spk.clone(),
        }],
    })
    .unwrap();
    bad_key_psbt.inputs[0].witness_utxo = Some(TxOut {
        value: Amount::from_sat(546),
        script_pubkey: bad_key_spk,
    });
    bad_key_psbt.inputs[0].tap_internal_key = Some(foreign_internal);
    bad_key_psbt.inputs[0].tap_merkle_root = bad_key_info.merkle_root();
    bad_key_psbt.inputs[0]
        .tap_scripts
        .insert(bad_key_cb, (lockbox_script.clone(), LeafVersion::TapScript));
    bad_key_psbt.inputs[0].sighash_type = Some(PsbtSighashType::from_u32(0x83));

    let bad_key_out = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sale",
            "review",
            "--psbt",
            &B64.encode(bad_key_psbt.serialize()),
        ])
        .output()
        .unwrap();
    assert_err_envelope(&bad_key_out, 14, "policy", "sale_lockbox_unsafe");

    // 3. Negative: Incomplete Taproot tree (hidden 2nd sibling leaf not in `tap_scripts`) MUST be rejected with `sale_lockbox_unsafe`!
    let hidden_escape_leaf = bitcoin::blockdata::script::Builder::new()
        .push_x_only_key(&marketplace_xonly)
        .push_opcode(OP_CHECKSIG)
        .into_script();
    let two_leaf_info = TaprootBuilder::new()
        .add_leaf(1, lockbox_script.clone())
        .unwrap()
        .add_leaf(1, hidden_escape_leaf)
        .unwrap()
        .finalize(&secp, seller_xonly)
        .unwrap();
    let two_leaf_spk = ScriptBuf::new_p2tr_tweaked(two_leaf_info.output_key());
    let two_leaf_cb = two_leaf_info
        .control_block(&(lockbox_script.clone(), LeafVersion::TapScript))
        .unwrap();
    let mut hidden_tree_psbt = Psbt::from_unsigned_tx(Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x34; 32]), 0),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(250_546),
            script_pubkey: pay_spk,
        }],
    })
    .unwrap();
    hidden_tree_psbt.inputs[0].witness_utxo = Some(TxOut {
        value: Amount::from_sat(546),
        script_pubkey: two_leaf_spk,
    });
    hidden_tree_psbt.inputs[0].tap_internal_key = Some(seller_xonly);
    hidden_tree_psbt.inputs[0].tap_merkle_root = two_leaf_info.merkle_root();
    // Deliberately disclose ONLY 1 of the 2 leaves!
    hidden_tree_psbt.inputs[0]
        .tap_scripts
        .insert(two_leaf_cb, (lockbox_script, LeafVersion::TapScript));
    hidden_tree_psbt.inputs[0].sighash_type = Some(PsbtSighashType::from_u32(0x83));

    let hidden_out = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "sale",
            "review",
            "--psbt",
            &B64.encode(hidden_tree_psbt.serialize()),
        ])
        .output()
        .unwrap();
    assert_err_envelope(&hidden_out, 14, "policy", "sale_lockbox_unsafe");

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn psbt_sign_batch_signs_multiple_entries_atomically_and_rejects_unsafe_entry() {
    let home = unique_dir("batch-home");
    let data_dir = unique_dir("batch-data");
    fs::create_dir_all(&home).unwrap();
    let dek_hex = "f6".repeat(32);

    let mnemonic = ZincMnemonic::parse(TEST_MNEMONIC).unwrap();
    let wallet = WalletBuilder::from_mnemonic(Network::Regtest, &mnemonic)
        .with_scheme(AddressScheme::Dual)
        .build()
        .unwrap();
    let payment_addr = wallet.peek_payment_address(0).unwrap().to_string();
    let taproot_addr = wallet.peek_taproot_address(0).to_string();
    let recipient_addr = wallet.peek_payment_address(1).unwrap().to_string();

    let pay_spk = Address::from_str(&payment_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();
    let tap_spk = Address::from_str(&taproot_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();
    let rec_spk = Address::from_str(&recipient_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();

    let payment_addr_1 = wallet.peek_payment_address(1).unwrap().to_string();
    let pay_spk_1 = Address::from_str(&payment_addr_1)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();

    let taproot_addr_1 = wallet.peek_taproot_address(1).to_string();
    let tap_spk_1 = Address::from_str(&taproot_addr_1)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();

    let funding_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x41; 32]), 0),
            ..Default::default()
        }],
        output: vec![
            // vout 0: clean payment UTXO #1
            TxOut {
                value: Amount::from_sat(100_000),
                script_pubkey: pay_spk.clone(),
            },
            // vout 1: Rune UTXO
            TxOut {
                value: Amount::from_sat(546),
                script_pubkey: tap_spk,
            },
            // vout 2: Inscribed UTXO (distinct taproot address)
            TxOut {
                value: Amount::from_sat(546),
                script_pubkey: tap_spk_1,
            },
            // vout 3: clean payment UTXO #2 (distinct address so each batch PSBT spends a distinct UTXO)
            TxOut {
                value: Amount::from_sat(100_000),
                script_pubkey: pay_spk_1,
            },
        ],
    };

    let (esplora, ord) =
        mock_rune_and_lockbox_backends(&funding_tx, None, "BATCHRUNE", "1:3", 200, 0, Some(2));

    let import = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--vault-key-env",
            "ZINC_WALLET_KEY",
            "--esplora-url",
            &esplora.base_url(),
            "--ord-url",
            &ord.base_url(),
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

    // Build 2 clean PSBTs spending distinct clean payment UTXOs.
    let make_clean_psbt = |vout: u32, amt: u64| {
        let tx = Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(funding_tx.compute_txid(), vout),
                ..Default::default()
            }],
            output: vec![
                TxOut {
                    value: Amount::from_sat(amt),
                    script_pubkey: rec_spk.clone(),
                },
                TxOut {
                    value: Amount::from_sat(99_000 - amt),
                    script_pubkey: pay_spk.clone(),
                },
            ],
        };
        let mut p = Psbt::from_unsigned_tx(tx).unwrap();
        p.inputs[0].witness_utxo = Some(funding_tx.output[vout as usize].clone());
        p.inputs[0].non_witness_utxo = Some(funding_tx.clone());
        B64.encode(p.serialize())
    };

    let psbt_a = make_clean_psbt(0, 10_000);
    let psbt_b = make_clean_psbt(3, 20_000);

    let batch_json = json!([
        { "id": "tx-a", "psbt": psbt_a, "sign_inputs": [0], "finalize": true },
        { "id": "tx-b", "psbt": psbt_b, "sign_inputs": [0], "finalize": false }
    ])
    .to_string();

    // 1. `--dry-run` previews without signing.
    let mut dry_child = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign-batch",
            "--batch-stdin",
            "--dry-run",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    dry_child
        .stdin
        .take()
        .unwrap()
        .write_all(batch_json.as_bytes())
        .unwrap();
    let dry_out = dry_child.wait_with_output().unwrap();
    assert_eq!(
        dry_out.status.code(),
        Some(0),
        "psbt sign-batch --dry-run failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&dry_out.stdout),
        String::from_utf8_lossy(&dry_out.stderr)
    );
    let dry_json = parse_json(&dry_out.stdout);
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["entries"].as_array().unwrap().len(), 2);

    // 2. Live `psbt sign-batch` signs both PSBTs under one unlock!
    let mut sign_child = clean_cmd(&home)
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
    sign_child
        .stdin
        .take()
        .unwrap()
        .write_all(batch_json.as_bytes())
        .unwrap();
    let sign_out = sign_child.wait_with_output().unwrap();
    assert_eq!(
        sign_out.status.code(),
        Some(0),
        "psbt sign-batch failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&sign_out.stdout),
        String::from_utf8_lossy(&sign_out.stderr)
    );
    let sign_json = parse_json(&sign_out.stdout);
    assert_eq!(sign_json["ok"], true);
    assert_eq!(sign_json["dry_run"], false);
    let signed_entries = sign_json["entries"].as_array().unwrap();
    assert_eq!(signed_entries.len(), 2);
    assert_eq!(signed_entries[0]["id"], "tx-a");
    assert_eq!(signed_entries[1]["id"], "tx-b");

    let signed_a = Psbt::deserialize(
        &B64.decode(signed_entries[0]["psbt"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    assert!(signed_a.inputs[0].final_script_witness.is_some());

    let signed_b = Psbt::deserialize(
        &B64.decode(signed_entries[1]["psbt"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(signed_b.inputs[0].partial_sigs.len(), 1);
    assert!(signed_b.inputs[0].final_script_witness.is_none());

    // 3. Atomic refusal: if entry 2 burns an inscription, the entire batch fails with exit 14!
    let mut burn_psbt = Psbt::from_unsigned_tx(Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(funding_tx.compute_txid(), 2),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(0),
            script_pubkey: ScriptBuf::new_op_return([]),
        }],
    })
    .unwrap();
    burn_psbt.inputs[0].witness_utxo = Some(funding_tx.output[2].clone());

    let bad_batch = json!([
        { "id": "tx-clean", "psbt": psbt_a, "sign_inputs": [0] },
        { "id": "tx-burn", "psbt": B64.encode(burn_psbt.serialize()), "sign_inputs": [0] }
    ])
    .to_string();

    let bad_out = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", &dek_hex)
        .args([
            "--agent",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "psbt",
            "sign-batch",
            "--batch",
            &bad_batch,
        ])
        .output()
        .unwrap();
    assert_err_envelope(&bad_out, 14, "policy", "policy_blocked");

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[path = "rune_workflows/mod.rs"]
mod rune_workflows;
