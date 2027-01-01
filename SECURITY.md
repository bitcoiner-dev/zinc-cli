# Security Policy

## Reporting a Vulnerability

Please report suspected security issues privately to the maintainers before public disclosure.

Include:
- impact summary,
- affected commands/flows,
- reproduction steps,
- any mitigation ideas you already validated.

Do not include mnemonic phrases, private keys, or wallet passwords in reports.

## Scope

This project is security-sensitive wallet software.

Areas of special concern:
- key and mnemonic handling,
- password input and storage behavior,
- PSBT signing and broadcast flows,
- profile locking and persistence integrity.

## Agent isolation and recovery

Use a dedicated signer OS identity and restrict the agent to the scoped MCP connection. Keep credentials, command execution as the signer, the data directory, grant management and operator approval outside the agent's reach. A client with unrestricted local access can alter writable policy or the operations journal. Protect backups of both. The journal includes unsigned PSBTs, recipient and asset information. Treat it as sensitive wallet data.

Grant accounting covers reviewed transfers for one profile and account on this signer. It depends on the local clock and journal. Separate copies of a wallet, linked signers and other software cannot share those limits automatically. Reloading an old data directory can roll back reservations.

Signature release cannot be undone by cancellation, revocation or a local timeout. After an uncertain response use the existing plan ID and reconcile its txid. Never clear a reservation solely because a provider could not find a transaction. See [agent transfers](./AGENT_TRANSFERS.md) for the recovery procedure.
