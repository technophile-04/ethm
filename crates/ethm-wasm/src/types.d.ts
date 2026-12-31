/** Lowercase or checksummed `0x` hex. */
export type Hex = `0x${string}`;

/** One block as a node served it. */
export interface Block {
  chain_id: number;
  block_hash: Hex;
  /**
   * Whether something other than this node vouches for `block_hash`, such as a
   * light client. With `false` no value is graded `chain`.
   */
  trusted: boolean;
  /** The header's RLP, or the block object of `eth_getBlockByNumber`. */
  header: Hex | object;
  /** The `result` of `eth_getBlockAccessList`, in any client's shape. */
  change_list: object[];
  /** The `transactions` of the block, in full. */
  transactions: object[];
  /** The `result` of `eth_getBlockReceipts`. */
  receipts: object[];
}

/** What transactions that are in no block would change. */
export interface Simulated {
  chain_id: number;
  /**
   * The changes, in the shape of `eth_getBlockAccessList`. The transaction at
   * position `n` has index `n + 1`.
   */
  change_list: AccountChanges[];
  transactions: SimulatedTransaction[];
}

/** One account of a Change List. An index is hex, as in `"0x1"`. */
export interface AccountChanges {
  address: Hex;
  storageChanges: { key: Hex; changes: { index: Hex; value: Hex }[] }[];
  storageReads: Hex[];
  balanceChanges: { index: Hex; value: Hex }[];
  nonceChanges: { index: Hex; value: Hex }[];
  codeChanges: { index: Hex; code: Hex }[];
}

/** What a transaction shows: keys are looked for in all of it. */
export interface SimulatedTransaction {
  /** Left out for a contract creation. */
  to?: Hex | null;
  input?: Hex;
  /** Another name for `input`, as wallets write it. Give one of the two. */
  data?: Hex;
  logs?: { address: Hex; topics: Hex[]; data: Hex }[];
}

/** What a caller may add. Every part can be left out. */
export interface Given {
  /** Files for one account from one index on are parts of one layout. */
  layouts?: LayoutFor[];
  /**
   * The inputs of the `KECCAK256` operations of a simulation. Each is hashed
   * again, so a wrong one places nothing.
   */
  preimages?: Hex[];
  /** Values from before the block. Without one, `old` is null. */
  prestate?: {
    slots?: Record<Hex, Record<Hex, Hex>>;
    codes?: Record<Hex, Hex>;
  };
}

/** A Layout File (EIP-8317) and the account it is for. */
export interface LayoutFor {
  account: Hex;
  /** The block access index it holds from. 0 when left out. */
  from_idx?: number;
  file: object;
  /** Its evidence. A file with none places values and proves no name. */
  envelope?: object;
  /**
   * The hash of the code the account runs. For a proxy, that of the
   * implementation. Needed when the file's `context` names code hashes.
   */
  code_hash?: Hex;
  /**
   * The factory that deployed the account, when the caller has established
   * it. Needed when the file's `context` names a factory and not the account,
   * as for a pool whose code differs with its immutables.
   */
  factory?: Hex;
}

/** What a Layout File says about itself. */
export interface ParsedLayout {
  /** The identity of the file. Facts name their layout by it. */
  id: Hex;
  /** The top-level labels, in the order of the file. */
  labels: Untrusted[];
  /** The code its `context` binds it to, or null when it names none. */
  code_hashes: Hex[] | null;
}

/** Names a value of a layout, from the outside in. */
export interface ValueName {
  /** The top-level label, then those of struct members. */
  labels: string[];
  /**
   * One for each mapping: the 32-byte ABI word of a value, so an address is
   * padded with zeros on the left, or the bytes of a `string` or `bytes`.
   */
  keys?: Hex[];
  /** One for each array. */
  indices?: Hex[];
}

/** An account, as a state root commits to it. */
export interface Account {
  address: Hex;
  /** `false` when the proof shows that the state has no such account. */
  exists: boolean;
  nonce: number;
  /** In wei, as decimal digits. */
  balance: string;
  storage_root: Hex;
  code_hash: Hex;
}

/** One slot, as a storage root commits to it. */
export interface SlotValue {
  slot: Hex;
  value: Hex;
}

export interface Header {
  number: number;
  hash: Hex;
  parent_hash: Hex;
  timestamp: number;
  state_root: Hex;
  /** Null before EIP-7928 is active. */
  change_list_hash: Hex | null;
}

export interface Decoded {
  /** `keccak256` of `stream_rlp`: the one hash two parties compare. */
  stream_hash: Hex;
  /** The canonical bytes of the stream. */
  stream_rlp: Uint8Array;
  header: StreamHeader;
  facts: Fact[];
  /** What the writes showed wrong about a layout. Its names are taken out. */
  contradictions: {
    layout: Hex;
    kind: string;
    entry: Untrusted;
    block: number;
    idx: number | null;
    account: Hex;
    slot: Hex;
    mask: Hex;
  }[];
  /** Prior values that would say more and were not given. */
  needs: { slots: Record<Hex, Hex[]>; codes: Hex[] };
}

export interface StreamHeader {
  format: number;
  chain_id: number;
  block_number: number;
  block_hash: Hex;
  value: "chain" | "unverified";
  change_list: Hex;
  layout_set: Hex;
  hint_set: Hex;
  prestate: Hex;
  /** Storage writes by class. Dark ones are always counted. */
  coverage: { writes: number; named: number; located: number; dark: number };
  /** Standard events held against the writes of their transaction. */
  checks: {
    idx: number;
    account: Hex;
    event: string;
    log: number | null;
    verdict: "matched" | "log_without_write" | "write_without_log";
    slots: Hex[];
  }[];
}

/**
 * Text a stranger wrote, cut at 64 characters. Show it as text: never as
 * HTML, and never as something this program says.
 */
export interface Untrusted {
  text: string;
  untrusted: true;
}

/** How a slot is computed, and the slot. */
export interface SlotPath {
  root: { slot: Hex } | { erc1967: string } | { erc7201: Untrusted } | { keccak: Untrusted };
  steps: (
    | { key: Hex; enc: "word" | "raw" | "hashed"; order: "key_slot" | "slot_key" }
    | { add: Hex }
    | "deref"
  )[];
  slot: Hex;
}

/** One change. What only a storage write has is null for the rest. */
export interface Fact {
  fact_id: Hex;
  idx: number;
  account: Hex;
  subject: "storage" | "balance" | "nonce" | "code";
  slot: Hex | null;
  new: Hex;
  old: Hex | null;
  path: SlotPath | null;
  naming: {
    layout: Hex;
    entry: Untrusted | null;
    keys: ValueKind[];
    indices: string[];
    values: NamedValue[];
  } | null;
  /** The changed bits no name explains. */
  unexplained: Hex | null;
  grades: {
    value: "chain" | "unverified";
    place: "hash" | "none" | null;
    name: ("build" | "getter" | "tested")[] | null;
    key_origin: "none" | "committed" | "supplied" | null;
  };
  /** The grades as the `ethm` binary prints them. */
  tokens: ("chain" | "hash" | "build" | "getter" | "tested" | "dark")[];
  class: "named" | "located" | "dark" | null;
}

export type ValueKind = "uint" | "int" | "address" | "bool" | "bytes" | "string" | "length";

export interface NamedValue {
  label: Untrusted[];
  indices: string[];
  kind: ValueKind;
  lo: number;
  bits: number;
  /** An integer as decimal digits, anything else as hex. */
  new: string;
  old: string | null;
  changed: boolean | null;
  valid: boolean;
  enum_name: Untrusted | null;
  text: Untrusted | null;
}
