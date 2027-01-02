# ethm

Reads live Ethereum with names and units, and proves it when you ask.

`ethm` is an Ethereum CLI for people and for agents. Nine commands say what an account, a transaction or a block is, call contracts, try a transaction before you sign it, say what contracts emitted and what changed in them, and show the source that runs. They work on mainnet, Base, Arbitrum, Optimism, Anvil or Hardhat on your machine, and any chain with a node of its own. There is nothing to set up, and no key is needed.

Each answer says on its first line what stands behind it. `rpc` is a node's word. On mainnet, Sepolia and Hoodi `ethm` can also prove what it prints against a signed block header, down to each storage write. The name is a working one, and the project is early.

| Command | Question |
| --- | --- |
| `ethm show <target>` | What is this? An address, an ENS name, a label, a transaction, a block or a handle |
| `ethm call <contract> <function> [args...]` | What does this function return? `--calls <call>` and `--batch [file]` ask for many at one block |
| `ethm sim <contract> <function> [args...]` | What would this transaction do? `--from`, `--value`, `--data`, `--tx`, `--bundle`, `--override`, `--writes` |
| `ethm logs [<contract>...] [<event>]` | What did they emit? `--last`, `--block`, `--where`, `--involving`, `--net`, `--group`, `--tx` |
| `ethm tail [<contract>...]` | What happened since my last look? `--follow` keeps printing |
| `ethm diff <contract> [<after>..<to>]` | What is different between two blocks? |
| `ethm why <contract> <function> [args...]` | What moved that? Also takes a View or a write by its handle, and a transaction that reverted |
| `ethm inspect <contract or handle>` | What does it hold, and what proves this line? |
| `ethm source <contract>` | What code runs here? `--abi`, `--fn`, `--file`, `--to`, `--layout` |

`ethm skills` is the manual by topic, and `ethm skills get core` is what an agent should read first. `ethm mcp` serves the same nine as tools. `ethm daemon status` says which networks, sessions and nodes are in use.

## Ask

The examples run on recorded answers, so you get the same text: `export ETHM_RPC_MAINNET=fixture:fixtures/rpc/mainnet-commands.json.gz`.

**What is this?** `show` takes an address, an ENS name, a label such as `USDC`, a transaction, a block number or `latest`:

```console
$ ethm show 0x000000000004444c5dc75cB358380D2e3dE08A90
mainnet PoolManager 0x0000…8a90 @c1 at block 26,750,029 · rpc · partial abi
code     its own · 0x785f…1293 · 23.4 KB · no proxy
source   PoolManager · partial match · solc 0.8.26 · 179 files
holds    36,590.598839 ETH
recent   last 10 blocks: 131 Swap · 8 Transfer · 4 ModifyLiquidity · 1 Initialize
reads    owner() 0x1a9c…35bc @c2
         protocolFeeController() 0x89a5…51db @c3
next     ethm logs @c1 Swap --last 50 --group id --top 5 · ethm source @c1 --abi
$ ethm show 0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045
mainnet "vitalik.eth" 0xd8da…6045 @c4 at block 26,750,029 · rpc · 4byte
name     its primary name
account  nonce 5,979 · delegates to AmbireAccount7702 0x5a7f…6f6d @c5 (EIP-7702)
holds    5.994036 ETH · 55.500364 "USDC" · 362.290488 "USDT" · 2.206368 "WETH" · 14.372082 "DAI" · 43.091714 "sUSDS" · 14 more
tokens   32 known tokens were checked, and no other
recent   nothing in the last 50 blocks · 5 older of its own
  @tx1  block 26,576,057  0x231b…8e63 @c6 "setContenthash"
  @tx2  block 26,576,006  0x231b…8e63 "setContenthash"
  @tx3  block 26,575,871  0x231b…8e63 "setContenthash"
  @tx4  block 26,575,670  0x231b…8e63 "setContenthash"
  @tx5  block 26,512,632  0x231b…8e63 "setContenthash"
next     ethm show @tx1
… not shown: 14 tokens · add --all to list them
```

**What does this function return?** Arguments can be written as `10ether`, `1e18`, `(a,b)` and `[a,b]`, and a name or a label stands for its address. Everything is asked in one batch at one block:

```console
$ ethm call 0x88e6A0c2dDD26FEEb64F039a2c41296FcB3f5640 slot0
mainnet UniswapV3Pool 0x88e6…5640 @c7 at block 26,750,029 · rpc · partial abi
slot0() @v1
  sqrtPriceX96                1,956,148,652,449,202,192,224,978,545,253,898 = 1,640.421519 "USDC" per "WETH"
  tick                        202,293
  observationIndex            630
  observationCardinality      724
  observationCardinalityNext  724
  feeProtocol                 68
  unlocked                    true
next     ethm why @v1 · ethm call @v1
$ ethm call --batch fixtures/calls/quotes.txt --unit amountOut=USDC
mainnet 3 calls at block 26,750,029 · rpc · partial abi · 2 round trips
@v2 UniswapV3QuoterV2 0x61ff…b21e quoteExactInputSingle(fee 500, …)  amountOut 16,391.617176 "USDC" · sqrtPriceX96After 1.956e33 · initializedTicksCrossed 1 · gasEstimate 98,770
@v3 UniswapV3QuoterV2 0x61ff…b21e quoteExactInputSingle(fee 3,000, …)  amountOut 16,324.805485 "USDC" · sqrtPriceX96After 1.958e33 · initializedTicksCrossed 1 · gasEstimate 98,706
@v4 UniswapV3QuoterV2 0x61ff…b21e quoteExactInputSingle(fee 100, …)  amountOut 16,294.137995 "USDC" · sqrtPriceX96After 1.969e33 · initializedTicksCrossed 7 · gasEstimate 271,938
next     ethm why @v2 · ethm call @v2
```

**What did it emit?** `logs` takes contracts and an event. It finds the logs of the last 50 blocks, of `--last 1h` or `--last 7d`, or of one with `--block <number>`, and `--net` says what they come to for each account. `--where to=PoolManager` and `--involving <account>` pick some of them, and `--group`, `--by` and `--top` put them in order. An amount has a unit only when its token said the same decimals in each of the blocks: a node with recent state alone cannot tell of older ones, so there it is a whole number and a note says so. The next ones run on `export ETHM_RPC_MAINNET=fixture:fixtures/rpc/mainnet-logs.json.gz`:

```console
$ ethm logs USDC Transfer --last 5 --net --top 2
mainnet USDC 0xa0b8…eb48 @c1 · Transfer · blocks 26,751,236..26,751,240 (48 s) · rpc · partial abi
449 events in 285 transactions
net of USDC 0xa0b8…eb48 · 465 accounts moved by 449 events · the 2 largest each way
  +8,000,000  0x2bc5…44cf @c2 · in @tx1
  +5,243,539.93  0x55fe…44b8 @c3 · largest +3,639,668.89 @tx2
  -7,999,999.9999  0x755b…702f @c4 · largest -8,000,000 @tx1
  -5,000,000  0x933b…fb9a @c5 · in @tx3
next     ethm show @tx1 · ethm show @c4
… not shown: 461 accounts · add --all to list them
$ ethm logs PoolManager Swap --last 10 --group id --top 5
mainnet PoolManager 0x0000…8a90 @c6 · Swap · blocks 26,751,231..26,751,240 (108 s) · rpc · partial abi
136 events in 103 transactions · 66 groups by id
     10  0xe500…a657  amount0 -90.043539 "USDC"  amount1 0.055592 "WETH"
      8  0xefb1…7804  amount0 -0.0419274 ETH  amount1 0.441005 "wTAO"
      6  0x395f…13a5  amount0 -33,613.135538 "USDC"  amount1 33,647.339311 "USDT"
      6  0x5993…615e  amount0 -26.028 ETH  amount1 0.840047 "WBTC"
      6  0x00b9…22d7  amount0 0.296646 ETH  amount1 -480.448129 "USDC"
… not shown: 61 groups · add --all to list them
$ ethm logs USDC Transfer --last 5 --where to=PoolManager --top 1
mainnet USDC 0xa0b8…eb48 @c1 · Transfer · blocks 26,751,236..26,751,240 (48 s) · rpc · partial abi
12 events in 10 transactions
@e1 block 26,751,240  from 0x0000…fad4 @c7, to PoolManager 0x0000…8a90 @c6, value 8.836101 "USDC" · @tx4
next     ethm inspect @e1 · ethm show @tx4
… not shown: 11 events · add --all to list them
```

An event with `--involving` or `--where` needs no contract: `ethm logs Transfer --involving vitalik.eth` asks the node for that topic in all of them. Some public nodes refuse such a question, and the answer says so.

`logs --verify` reads the receipts of up to 64 blocks and holds them to the headers, so it also proves that no log was left out.

**What happened, and what changed?** `tail` says for each block what the contracts emitted, who called them and what moved, and the next `tail` starts where this one ended. `diff` compares the code and what the contract's functions return at two blocks. Both know a View that you asked for before. Where a chain has Change Lists, `tail` counts the storage writes of each block and `diff` names those it can, beside the rest. These run on `export ETHM_RPC_MAINNET=fixture:fixtures/rpc/mainnet-changes.json.gz`:

```console
$ ethm tail 0x88e6A0c2dDD26FEEb64F039a2c41296FcB3f5640 --last 4
mainnet UniswapV3Pool 0x88e6…5640 @c1 · blocks 26,751,237..26,751,240 (36 s) · rpc · 4byte
block 26,751,237  7 Swap · 14 Transfer · net -1,438.657091 "USDC" +0.902972 "WETH"
  @tx1  Swap amount0 39.9968 "USDC", amount1 -0.0246798 "WETH", sqrtPriceX96 1,619.816834 "USDC" per "WETH", 4 more fields @e1 and 2 more events · from 0xada5…f7cb @c2
  … 6 more
block 26,751,238  1 Swap · 2 Transfer · net +18,848.581087 "USDC" -11.627147 "WETH"
  @tx2  Swap amount0 18,848.581087 "USDC", amount1 -11.627147 "WETH", sqrtPriceX96 1,620.815661 "USDC" per "WETH", 4 more fields @e2 and 2 more events · from 0xc8df…ebfe @c3
2 blocks with no events or calls
next     ethm show @tx1
$ ethm diff USDC
mainnet USDC 0xa0b8…eb48 @c4 · after block 26,751,230 to 26,751,240 · rpc · partial abi
events   863 Transfer @e3 · 94 Approval @e4 · 18 Mint @e5 · 4 AuthorizationUsed @e6 · 3 Burn
reads    1 of 17 functions changed
  totalSupply()  46,976,303,564.418015 → 46,973,640,518.752111 "USDC"
next     ethm inspect @e3
```

**What would this transaction do?** `sim` tries it on the newest block and never signs or sends it. The node says what moves, what may be taken from whom and what is emitted. The same transaction runs here too, which adds the storage writes, and the two are compared: a line that starts with `!!` says where they differ. These run on `export ETHM_RPC_MAINNET=fixture:fixtures/rpc/mainnet-sim.json.gz`:

```console
$ ethm sim 0x68b3465833fb72A70ecDF485E0e4C7bD8665Fc45 'exactInputSingle((address,address,uint24,address,uint256,uint256,uint160))' '(0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2,0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48,500,0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045,100000000000000000,1,0)' --value 0.1ether --from 0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045
mainnet simulation @s1 on block 26,752,639 · would succeed · simulated on rpc state · partial abi
call     SwapRouter02 0x68b3…fc45 @c1 exactInputSingle(params (tokenIn 0xc02a…6cc2, tokenOut 0xa0b8…eb48, fee 500, recipient 0xd8da…6045, amountIn 100,000,000,000,000,000, amountOutMinimum 1, sqrtPriceLimitX96 0)) · sends 0.1 ETH
from     0xd8da…6045 @c2
returns  amountOut 158,529,842
moves    0xd8da…6045  -0.1 ETH  +158.529842 "USDC"
         UniswapV3Pool 0x88e6…5640 @c3  -158.529842 "USDC"  +0.1 "WETH"
         WETH 0xc02a…6cc2 @c4  +0.1 ETH
approval none changed
events   2 Transfer · 1 Deposit · 1 Swap
state    6 writes in 3 contracts · 1 named · 5 unnamed · --writes lists them
gas      119,827 · about 0.00000820998 ETH
checked  the node's run and the run here agree
next     ethm inspect @s1 · ethm show @c1
$ ethm sim 0xBC4CA0EdA7647A8aB7C2061c2E118A18a936f13D setApprovalForAll 0x1E0049783F008A0085193E00003D00cd54003c71 true --from 0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045 --writes
mainnet simulation @s2 on block 26,752,639 · would succeed · simulated on rpc state · partial abi
call     BoredApeYachtClub 0xbc4c…f13d @c5 setApprovalForAll(operator 0x1e00…3c71 @c6, approved true)
from     0xd8da…6045 @c2
moves    nothing
approval 0x1e00…3c71 may take every item of BoredApeYachtClub 0xbc4c…f13d from 0xd8da…6045
events   1 ApprovalForAll
state    1 write in 1 contract · 0 named · 1 unnamed
gas      46,196 · about 0.00000316513 ETH
checked  the node's run and the run here agree
  BoredApeYachtClub 0xbc4c…f13d
    _operatorApprovals[0xd8da…6045][0x1e00…3c71]?  false → true
next     ethm inspect @s2 · ethm show @c5
```

`--to` with `--data` takes raw calldata, `--tx` a signed transaction, and `--bundle [file]` several in order, each on what those before it left. `--override` assumes something else: `balance:<address>=10ether`, `slot:<address>:<slot>=<value>`, `code:<address>=<hex or file>`, or what a getter returns, as in `'USDC.balanceOf(<address>)=1000e6'`. On a chain with other rules than Ethereum's, such as Base, only the node runs it and there are no storage writes.

**Why did it revert, and why did that move?** `show` runs a transaction that reverted again on the state before its block, and `why` has the calls down to the one that failed. `why` with a function has the blocks that moved what it returns:

```console
$ ethm show 0x0462b41819be42c0e865882fde4839ce27b682f7787aba673cf55af4f1dbff26
mainnet tx 0x0462…ff26 @tx1 · block 26,752,608 index 185 · reverted · rpc · not final
from     0x07ae…0e67 @c7 → Ethereum_SpokePool 0x5c7b…35c5 @c8
call     fillRelay(…) with 3 arguments
reverted RelayFilled() · replayed on the state before its block
paid     0.00000358372 ETH · gas 43,008 of 112,962
next     ethm why @tx1 · ethm inspect @tx1
$ ethm why @tx1
mainnet tx 0x0462…ff26 @tx1 · block 26,752,608 index 185 · reverted · rpc · not final
reverted RelayFilled() · replayed on the state before its block
path     Ethereum_SpokePool 0x5c7b…35c5 @c8 fillRelay(…) with 3 arguments
         → delegatecall Ethereum_SpokePool 0x5c7b…35c5 by the code of Ethereum_SpokePool 0x456a…8e84 @c9 fillRelay(…) with 3 arguments · reverted RelayFilled()
next     ethm show @tx1 · ethm show @c8
$ ethm why 0x88e6A0c2dDD26FEEb64F039a2c41296FcB3f5640 slot0 --last 5
mainnet UniswapV3Pool 0x88e6…5640 @c3 slot0() @v1 · blocks 26,752,635..26,752,639 (48 s) · rpc · partial abi
moved    sqrtPriceX96 1,586.057373 → 1,586.095792 "USDC" per "WETH" · in 2 of 5 blocks
  block 26,752,637  sqrtPriceX96 1,586.057385 → 1,586.095792 "USDC" per "WETH" · 1 Swap · @tx2
  block 26,752,636  sqrtPriceX96 1,586.057373 → 1,586.057385 "USDC" per "WETH" · 1 Swap · @tx3
next     ethm show @tx2 · ethm call @v1
the events are beside the move: which step of a block did it only Change Lists say, and this chain has none yet
```

**What code is that?** `source` follows a proxy to the code that runs. `--abi` has its functions by what they do, `--fn` the text of one function wherever it is, `--file` one file, and `--to <directory>` writes them all for your editor. These run on `export ETHM_RPC_MAINNET=fixture:fixtures/rpc/mainnet-commands.json.gz` again:

```console
$ ethm source USDC --abi
mainnet USDC 0xa0b8…eb48 @c1 at block 26,750,029 · rpc · partial abi
code     zeppelinos proxy → 0x4350…02dd @c2 · 0xcdfb…e3ea · 22.9 KB
source   FiatTokenV2_2 · partial match · solc 0.6.12 · 23 files
read    24  CANCEL_AUTHORIZATION_TYPEHASH()(bytes32) · DOMAIN_SEPARATOR()(bytes32) · PERMIT_TYPEHASH()(bytes32) · RECEIVE_WITH_AUTHORIZATION_TYPEHASH()(bytes32) · … 20 more
write   31  approve(address,uint256) · blacklist(address) · burn(uint256) · cancelAuthorization(address,bytes32,uint8,bytes32,bytes32) · cancelAuthorization(address,bytes32,bytes) · … 26 more
events  17  Approval(address,address,uint256) · AuthorizationCanceled(address,bytes32) · AuthorizationUsed(address,bytes32) · Blacklisted(address) · BlacklisterChanged(address) · … 12 more
errors   0
next     ethm source @c1 --fn approve
$ ethm source USDC --fn transfer
mainnet USDC 0xa0b8…eb48 @c1 at block 26,750,029 · rpc · partial abi
code     zeppelinos proxy → 0x4350…02dd @c2 · 0xcdfb…e3ea · 22.9 KB
source   FiatTokenV2_2 · partial match · solc 0.6.12 · 23 files
…/stablecoin-evm-private-eurc-mainnet-eth/contracts/v1/FiatTokenV1.sol · lines 279-295
|     /**
|      * @notice Transfers tokens from the caller.
|      * @param to    Payee's address.
|      * @param value Transfer amount.
|      * @return True if the operation was successful.
|      */
|     function transfer(address to, uint256 value)
|         external
|         override
|         whenNotPaused
|         notBlacklisted(msg.sender)
|         notBlacklisted(to)
|         returns (bool)
|     {
|         _transfer(msg.sender, to, value);
|         return true;
|     }
@openzeppelin/contracts/token/ERC20/IERC20.sol · lines 19-26 · only declared
next     ethm source @c1 --abi
```

About every answer:

- The first line ends with two claims that are never added up. `rpc` says that a node gave the values and nothing checked them. The second is there when names are weaker than source that compiles to exactly this code: `local abi`, `partial abi`, `given abi`, `4byte` or `no abi`.
- A number is scaled only where a rule for that exact function or event, or your `--unit`, says of which token it is an amount. Everything else is printed as it is.
- Symbols, names and revert reasons are quoted, for anybody can have written them. A symbol never stands for an address: `USDC` above is a label that ships with `ethm`, and the card prints the address it means. Your own labels go in `labels/<chain>.json` in the config directory, and contracts in the `broadcast/` of a Foundry project have theirs.
- A block is named by its number or by how far back it is: `--block -10`, `--from latest-50`, `diff <contract> -20..latest`.
- `--strict` exits 3 when a value is not proven. `--verify` proves what can be, and says what could not.

## Use it in your own project

Point it at the node on your machine and run it anywhere inside a Foundry or a Hardhat project. The names come from the build in `out/` or `artifacts/`, and a contract that a script deployed is a label by the name it has in `broadcast/`. Nothing has to be verified or published, and nothing of a local chain is kept from one command to the next, so a chain that was started again is never mixed up with the old one.

These run in `fixtures/artifacts/upgrade`, where one script deployed a proxy to Anvil and another one upgraded it: `export ETH_RPC_URL=http://127.0.0.1:8545`.

```console
$ ethm show CounterProxy
local CounterProxy 0xe7f1…0512 @c1 at block 4 · rpc · local abi
code     erc1967 proxy → CounterV2 0xcf7e…0fc9 @c2 · 0x2723…0c00 · 2.0 KB
source   CounterV2 · built on this machine · solc 0.8.30
holds    0 ETH
recent   last 5 blocks: 2 Upgraded · 1 Added · 1 Stepped
reads    owner() 0xf39f…2266 @c3
         count() 5
         step() 2
next     ethm logs @c1 Upgraded --last 50 --group implementation --top 5 · ethm source @c1 --abi
$ ethm source CounterProxy --fn setStep
local CounterProxy 0xe7f1…0512 @c1 at block 4 · rpc · local abi
code     erc1967 proxy → CounterV2 0xcf7e…0fc9 @c2 · 0x2723…0c00 · 2.0 KB
source   CounterV2 · built on this machine · solc 0.8.30 · 2 files
src/CounterV2.sol · lines 23-26
|     function setStep(uint256 step_) external onlyOwner {
|         step = step_;
|         emit Stepped(step_);
|     }
next     ethm source @c1 --abi
$ ethm sim CounterProxy 'add(uint256)' 1 --from 0x00000000000000000000000000000000deadbeef
local simulation @s1 on block 4 · would revert · simulated on rpc state · local abi
call     CounterProxy 0xe7f1…0512 @c1 add(amount 1)
from     0x0000…beef @c4
reverts  NotOwner(caller 0x0000…beef)
state    no writes
gas      29,131 · about 0.0000197422 ETH
checked  the node's run and the run here agree
path     CounterProxy 0xe7f1…0512 add(amount 1)
         → delegatecall CounterProxy 0xe7f1…0512 by the code of CounterV2 0xcf7e…0fc9 @c2 add(amount 1) · reverted NotOwner(caller 0x0000…beef)
next     ethm inspect @s1 · ethm show @c1
$ ethm diff CounterProxy --last 2
local CounterProxy 0xe7f1…0512 @c1 · after block 2 to 4 · rpc · local abi
!! block 4 @tx1  runs CounterV2 0xcf7e…0fc9 @c2, before Counter 0x5fbd…0aa3 @c5
events   1 Stepped @e1 · 1 Upgraded @e2
reads    1 of 3 functions changed
  step()  2, and no answer before
next     ethm show @tx1 · ethm inspect @e1
```

A file that was edited since the last build is left out of `source`, with a line that says so: it is not what runs.

## Prove it

**Can that be proven?** With `--verify` a call runs here on state that was checked against a signed header. The node only says which places to prove first ([ADR 0018](docs/adr/0018-access-hint-chooses-what-to-prove-first.md)), so a quote that reads 269 slots takes three round trips. A recording has no signed header, so this one is trusted because you chose it: `export ETHM_RPC_MAINNET=fixture:fixtures/rpc/mainnet-verify.json.gz`.

```console
$ ethm call UniswapV3QuoterV2 quoteExactInputSingle '(WETH,USDC,1000ether,500,0)' --verify
mainnet UniswapV3QuoterV2 0x61ff…b21e @c1 at block 26,752,668 · proven · partial abi
quoteExactInputSingle(params (tokenIn 0xc02a…6cc2, tokenOut 0xa0b8…eb48, amountIn 1,000,000,000,000,000,000,000, fee 500, sqrtPriceLimitX96 0)) @v1
  amountOut                1,506,686,085,786
  sqrtPriceX96After        2,128,813,208,498,383,841,489,545,650,961,428
  initializedTicksCrossed  123
  gasEstimate              3,148,526
next     ethm why @v1 · ethm call @v1
```

### Why there is something to prove

An Ethereum node holds bytecode and raw storage slots. Block 4,318,120 on Hoodi wrote this, among other things:

```text
account 0x0000f90827f1c53a10cb7a02335b175320002935
slot    0x5b6
value   0xdec3177563237f18a489d6dc4f300d1e754910209aaf379b2051cf91b8dac737
```

Every byte of that can be checked against the block header. None of it says what changed. You have to already know that this account is the [EIP-2935](https://eips.ethereum.org/EIPS/eip-2935) history contract, that it keeps block hashes in a ring of 8,191 slots, and that slot `0x5b6` is where block 4,318,119 lands, to read the value as the parent block's hash.

For most contracts that knowledge lives off chain, in an explorer or a source repository. There it has names, and nobody can check that those names belong to the code that is running.

### How it is proven

Since [EIP-7928](https://eips.ethereum.org/EIPS/eip-7928), every block header commits to a **Change List**: every account the block touched and every storage slot it wrote, with the new values. `ethm` starts from that list and adds only what anybody can check again.

- **Where a slot sits.** A mapping entry lives at `keccak256(key, position)`. Most keys already appear in the block's own logs and calldata, so a claimed key is confirmed with one hash and needs no trust in whoever supplied it.
- **What it is called.** Storage layouts are [EIP-8317](https://eips.ethereum.org/EIPS/eip-8317) files matched by code hash. Each entry carries its own evidence and is scored against live writes.
- **What it means.** A variable name is not always the meaning: a token's stored number can be shares and not a balance. The contract's own read functions run locally on checked state, with everything they read recorded, so a changed value can be traced to the writes that moved it.

Every line of output says what backs it. A write that nothing explains is counted and shown as a **Dark Write**, never dropped. [GLOSSARY.md](GLOSSARY.md) defines the terms.

### What a contract holds

```sh
export ETHM_CHAIN=hoodi   # or sepolia, or mainnet, which is the default
ethm inspect <address>
ethm tail <address> --writes --follow
```

The first command starts a process in the background that keeps connections, checked data and your place, and stops after an hour with nothing to do. It reads a public node, and takes no block from it on trust: a light client follows the sync committee's signatures, and every value is checked against a header they signed. What a header does not commit to is printed as `UNVERIFIED`.

The examples from here on run on a recorded stretch of Hoodi, so you get the same text: `export ETHM_CHAIN=hoodi ETHM_SESSION=hoodi ETHM_RPC_HOODI=fixture:fixtures/chains/hoodi-upgrade`.

**What does it hold?** The contract was upgraded one block ago, so that comes first. The values are read with the layout of the code it runs now:

```console
$ ethm inspect 0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d
hoodi 0xd5cb…fe1d @c1 EtnaSignalService at block 4,317,230 · checked · not final
!! block 4,317,229 tx 41 @tx1  runs 0x33be…ac66 @c2, before 0x98cb…1437 @c3
code    erc1967 → 0x33be…ac66  0x4931…15bb · proxy ERC1967Proxy 0x6932…dab2
source  EtnaSignalService · exact match · 0.8.30+commit.73712a01
layout  0x5d56…d843 · the compiler's own for this code
storage non-empty
account     0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d
code        0x69323f372883332e7c3b736f2ec1969dfc19e449cabd1edb5d95cb7fe6b9dab2
runs        0x33bea512f3cecd1327fbfdc95e1b96449cbaac66, found by erc1967
its code    0x4931e287b88116027068c8acf1107bb997414ee52f6269f308d8cebe82a115bb
layout      0x5d5664be809f9baca951d4c76a70f2230ac8f647c966fbfa44960e02f716d843
recent  last 4 blocks: 1 write · named 0 (0%) located 1 (100%) dark 0 (0%)
values
  _initialized  1  chain build
  _initializing  false  chain build
  _owner  0x3734cDa0435FDE5FA43bFEf1BAc773bD7046BF83  chain build
  _pendingOwner  0x0000000000000000000000000000000000000000  chain build
  __reentry  0  chain build
  __paused  1  chain build
```

**What was written?** With `--writes`, `tail` has each storage write, named by the code that ran at that exact transaction:

```console
$ ethm tail 0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d --writes --from 4317225
hoodi blocks 4,317,225..4,317,230 · 0xd5cb…fe1d @c1 EtnaSignalService · 5 writes · named 3 (60%) located 2 (40%) dark 0 (0%) · checked · not final
block 4,317,225 · 4 writes · named 3 (75%) located 1 (25%) dark 0 (0%)
!! tx 0 @tx2  runs 0x98cb…1437 @c3, before no code
  @w1  tx 0  _initialized  0 → 1  chain build
  @w2  tx 0  _owner  0x0000…0000 → 0x3734…bf83  chain build
  @w3  tx 0  __paused  0 → 1  chain build
  @w4  tx 0  erc1967.implementation  0 → 0x98cb…1437  chain hash
block 4,317,229 · 1 write · named 0 (0%) located 1 (100%) dark 0 (0%)
!! tx 41 @tx1  runs 0x33be…ac66 @c2, before 0x98cb…1437
  @w5  tx 41  erc1967.implementation  0x98cb…1437 → 0x33be…ac66  chain hash
```

**What is different between two blocks?** `diff --writes` compares the storage after one block with that after another, whatever happened in between:

```console
$ ethm diff 0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d 4317225..4317230 --writes
hoodi 0xd5cb…fe1d @c1 EtnaSignalService · after block 4,317,225 to 4,317,230 · 1 write, 1 place changed: named 0 located 1 dark 0 · checked · not final
!! block 4,317,229 tx 41 @tx1  runs 0x33be…ac66 @c2, before 0x98cb…1437 @c3
  @w5  block 4,317,229 tx 41  erc1967.implementation  0x98cb…1437 → 0x33be…ac66  chain hash
```

**Why should I believe it?** `show --writes` has what a transaction or a block wrote. Every `@` is a handle for the next command, and `inspect` prints whole hashes and each step from a key to the slot:

```console
$ ethm show 0x07a7e371178afbdd6ad7af680ab388a7602e0485b65537326dc59f8aeffd201a --writes
hoodi block 4,317,229 tx 40 @tx3 · 2 writes · named 2 (100%) located 0 (0%) dark 0 (0%) · checked · not final
0x22a1…df1c @c4  EEZ  2 writes
  @w6  tx 40  verificationByRollup[1].lastVerifiedBlock  4,317,222 → 4,317,229  chain hash build
  @w7  tx 40  rollups[1].root  0x9ca1…5169 → 0xde61…f13d  chain hash build
$ ethm inspect @w6
@w6 · hoodi block 4,317,229 0x8e84bacaef2e03f4c2af550d9d534585c7f31cb32de5a11e234850826a25d377 · checked · not final
fact_id     0xc4b9b0edfeb93cd55e537e4a50dfd317132bfa255e1fe8b722f553e3519dfb81
account     0x22a1a2e27197503ed8ac96e2650f9250883adf1c @c4
written by  tx 40 0x07a7e371178afbdd6ad7af680ab388a7602e0485b65537326dc59f8aeffd201a @tx3
grades      chain hash build
old         0x000000000000000000000000000000000000000000000000000000000041e026
new         0x000000000000000000000000000000000000000000000000000000000041e02d
slot        0xa15bc60c955c405d20d9149c709e2460f1c2d9a497496a7f46004d1772c3054c
value       verificationByRollup[1].lastVerifiedBlock = 4,317,229 · bits 0-63
value       verificationByRollup[1].entryQueueIndex = 0 · bits 64-127
value       verificationByRollup[1].entryQueueLength = 0 · bits 128-191
value       verificationByRollup[1].staticEntryQueueIndex = 0 · bits 192-255
layout      0xb985374e35ee5ee334731e212cfacc376796fef0a89f8e709c7e1e265c7fd689
place       slot 3[1]
  start       slot 3 = 0x0000000000000000000000000000000000000000000000000000000000000003
  keccak256   0x0000000000000000000000000000000000000000000000000000000000000001
            . 0x0000000000000000000000000000000000000000000000000000000000000003
            = 0xa15bc60c955c405d20d9149c709e2460f1c2d9a497496a7f46004d1772c3054c
  that is the slot written, so the place is proven
keys        found in this block's calldata, logs or values, which the header commits to
code        0xb129fcd380a45e6ed216af1d6f91fea79a9f38ae23a4d952e5dee584807665c7
runs        0xb38b7608e12885b757356e4dc3ed304479f195f0 @c5, found by erc1967
its code    0x9aea893d2a63b11d916cc7105610071d54d78aa1bf6fc8a0c1837f685f292828
evidence    build: source from sourcify, exact match for code 0x9aea893d2a63b11d916cc7105610071d54d78aa1bf6fc8a0c1837f685f292828
```

**Which write moved it?** On this chain, and with `--verify`, `why` runs one of the contract's own functions here, on checked state, and records everything it reads. When the answer moves, the writes that moved it are known. A write leads on to the transaction behind it:

```console
$ ethm why 0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d impl --block 4317229
hoodi 0xd5cb…fe1d @c1 EtnaSignalService at block 4,317,229 · checked · not final
impl() @v1  0x33be…ac66  view chain · reads 1 slot in 2 accounts
block 4,317,229
  tx 41 @tx1  0x98cb…1437 → 0x33be…ac66
    @w5 erc1967.implementation  0x98cb…1437 → 0x33be…ac66  chain hash
$ ethm why @w5
hoodi block 4,317,229 tx 41 @tx1 · checked · not final
write @w5 0xd5cb…fe1d @c1 EtnaSignalService
  erc1967.implementation  0x98cb…1437 → 0x33be…ac66  chain hash
from   0x3734…bf83 @c6, who signed it
calls  0xd5cb…fe1d EtnaSignalService upgradeTo(newImplementation 0x33be…ac66)
logs   log 0 Upgraded matched
```

A function that reads the clock moves with no write at all, and `why` says so. `ethm skills get views` has examples of both.

**Is the layout in my repo the one that is deployed?** A slot constant in a script or a test is a guess about the chain. This checks it, and exits 4 when it is wrong:

```console
$ ethm show 0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d --check-slot 0=_owner --max-chars 250
hoodi 0xd5cb…fe1d @c1 EtnaSignalService at block 4,317,230 · checked · not final
!! slot 0 is not _owner: the deployed layout has _initialized and 1 more there, and _owner is at slot 51
!! block 4,317,229 tx 41 @tx1  runs 0x33be…ac66 @c2, before 0x98cb…1437 @c3
code    erc1967 → 0x33be…ac66  0x4931…15bb · proxy ERC1967Proxy 0x6932…dab2
source  EtnaSignalService · exact match · 0.8.30+commit.73712a01
layout  0x5d56…d843 · the compiler's own for this code
recent  last 4 blocks: 1 write · named 0 (0%) located 1 (100%) dark 0 (0%)
values
… not shown: 6 values · add --all to list them
error: 0xd5cb…fe1d: slot 0 is not _owner: the deployed layout has _initialized and 1 more there, and _owner is at slot 51
hint: the contract runs another layout than the one you read; `ethm source <contract> --layout` has the deployed one
```

## Settings

`--delta` prints only what changed since this session's last look, `--session <name>` keeps agents apart, and `--json` prints one typed object that is never cut.

| Setting | Effect |
| --- | --- |
| `--chain`, `ETHM_CHAIN` | `mainnet`, `base`, `arbitrum`, `optimism`, `sepolia`, `hoodi`, `local`, or a chain id with `--rpc`. `show` takes several, as `--chain mainnet,base`, and asks them at the same time. `--network` and `ETHM_NETWORK` are older names for the same, and keep working |
| `--rpc`, `ETHM_RPC_<NETWORK>`, `ETH_RPC_URL` | Your own node, or `fixture:<path>` for a recording. `--rpc-url` is the same, and `ETH_RPC_URL` is used when nothing else names a node. Nobody else is asked about the chain then, see [Who is asked](#who-is-asked) |
| `--timeout` | How long the whole command may take, with reading `--batch` and starting the background process. Without it a node has 10 seconds for what it is asked to say. The exit code is 5 when it was not enough |
| `--abi <file>` | An ABI for a contract that nobody has verified, for what a node says. Repeatable. Each file is for the contract that was asked for, or for one that runs the code in it. In a `--batch` it names only what nobody else describes |
| `--block finalized` | Read a block that cannot be undone. On mainnet that is 64 blocks or more behind the head, and public nodes take up to half a minute for one proof of state that old, or refuse it. For state more than 40 blocks behind the head, `ethm` gives the default node 0.8 seconds for a request, and one you name 10, and then exits 5: `--rpc` names a node that keeps all state. Newer state, such as for a `tail`, is waited for |
| `--bal-rpc`, `ETHM_BAL_RPC_<NETWORK>` | Another node for Change Lists, when the first does not serve them |
| `--beacon`, `ETHM_BEACON_<NETWORK>` | The light client's beacon node, or `none`. Headers are then unverified, and nothing gets `chain`. A node that does not answer has the same effect, and the answer says so. A head that fails a check is an error |
| `--registry`, `ETHM_REGISTRY` | A directory or a URL with layouts, for blocks and contracts nobody asked Sourcify about. See [Make a registry](#make-a-registry) |
| `--registry-root`, `ETHM_REGISTRY_ROOT` | The Snapshot of that registry to read, by its hash. Without it, names from a URL have no grade |
| `--checkpoint` | The beacon block root to start the light client from, in place of a checkpoint service |
| `--idle-timeout`, `ETHM_IDLE_TIMEOUT_MS` | How long the background process stays with nothing to do. 0 is for ever |
| `ETHM_HOME` | One directory for the socket, the cache and the sessions, in place of the XDG ones |

### Who is asked

With no node named, `ethm` asks the public node in the profile of the chain. Such a node drops old state, and receipts after some days. For mainnet, Base and Optimism the profile also has nodes that keep all of it, and they are asked for what is gone and for nothing else. The answer names each of them in a note, and `--json` in `trust.archives`.

A node that you name, by `--rpc` or in the environment, has nobody behind it. What it does not keep is missing from the answer, which says so. Names of functions still come from Sourcify and its signature database, and ENS names from a node of mainnet.

`show <wallet> --history 30` has the last 30 transactions of a wallet, up to 50. What a search found is kept once it is final, so one that ran out of time goes on where it ended.

ENS names are resolved by the node, and the answer says so: that is the one thing here nobody checks. So `--strict` exits 3 for a name, in every command, and for the handle that came from one. Give the address to have an answer with nothing unchecked in it.

## Use it from an agent

An agent with a shell needs nothing more than `ethm skills get core`. For one that speaks MCP, `ethm mcp` serves the same commands as tools over stdin and stdout:

```json
{ "mcpServers": { "ethm": { "command": "ethm", "args": ["mcp"] } } }
```

There are nine tools: `ethm_show`, `ethm_call`, `ethm_sim`, `ethm_logs`, `ethm_tail`, `ethm_diff`, `ethm_why`, `ethm_inspect` and `ethm_source`. `--tools all` adds several calls in one, the state of the daemon and the skills. A tool gives the text its command prints, inside the same cap, and the object of `--json` beside it. It shares sessions and handles with the terminal, and an answer that fails a check or a `--strict` policy comes back as an error. A call can choose its network, session and block. The node, the light client and the policy are for whoever starts the server. `ethm skills get mcp` has examples.

## Use it in a wallet

`ethm-wasm` is the same decoder for a web page, Node, Bun or a Worker, with TypeScript types. It takes a block as a node served it, checks every part against the block hash, and gives the Facts with the canonical bytes that the native build gives. `cargo xtask wasm-test` builds the package into `target/ethm-wasm` and runs this:

```js
import { readFileSync } from "node:fs";
import { decodeBlock, initSync } from "./target/ethm-wasm/ethm_wasm.js";

// On a web page: await init()
initSync({ module: readFileSync("target/ethm-wasm/ethm_wasm_bg.wasm") });

const { chain_id, block_hash, header_rlp, change_list, transactions, receipts } =
  JSON.parse(readFileSync("fixtures/blocks/hoodi-4318120-geth.json", "utf8"));

// `trusted` says that something other than this node vouches for the hash.
const { stream_hash, header, facts } = decodeBlock({
  chain_id, block_hash, trusted: true, header: header_rlp, change_list, transactions, receipts,
});
console.log(header.coverage, stream_hash);
console.log(facts.find((fact) => fact.class === "located").tokens);
```

```text
{ dark: 10, located: 1, named: 0, writes: 11 } 0x4243519c0b353e0ce8445455bc0732fa64b9de4cabb6ca27be0a845b2e2709e5
[ 'chain', 'hash' ]
```

`decodeSimulated` does the same for what a transaction would change before it is signed. No value of it is ever graded `chain`. Both take Layout Files, the inputs of the `KECCAK256` operations a simulation ran, and values from before the block. A part that does not match the header throws, and nothing of the block is returned. A layout whose `context` names a factory needs the `factory` that deployed the account.

The steps are there on their own too. `verifyHeader`, `verifyChangeList`, `verifyAccount` and `verifyStorage` each check one thing a node said, the last two from an `eth_getProof` result. `parseLayout` reads a Layout File, and `slotOf` says which slot a name in it leads to.

## Read a recorded block

`ethm diff` also takes one recorded block and answers what it changed. It checks the header against the block hash, then the Change List, the transactions and the receipts against the header, and only then decodes. Here is Sepolia block 12,443,005 with two Layout Files whose source is an exact match on Sourcify:

```console
$ ethm diff fixtures/blocks/sepolia-12443005-geth.json --layout fixtures/layouts/sourcify/sepolia-bonding-curve.json --layout fixtures/layouts/sourcify/sepolia-kenomic-test-dollar.json
sepolia block 12,443,005 · 686 writes · named 441 (64%) located 168 (24%) dark 77 (11%) · checked
tx 11  0xfbe4…d41e  code changed  chain
tx 12  0x7371…1349  code changed  chain
dark  0xdafb…422e  27 writes  chain dark
dark  0x7371…1349  5 writes  chain dark
dark  0xfbe4…d41e  5 writes  chain dark
dark  0xa73a…54ad  4 writes  chain dark
0x1193…4c81  278 writes
  tx 48  _creatorFeeAccrued[0x2b14…eb8b]  → 10,368,944  chain hash build
  tx 48  _protocolFeeAccrued[0x4eef…9d61]  → 1,627,456,821,957  chain hash build
  tx 48  _state[0x2b14…eb8b].buybackEngine  → 0x309a…466b  chain hash build
  tx 48  _state[0x2b14…eb8b].preGraduationReferenceBlock  → 12,443,005  chain hash build
logs  126 Transfer matched their writes
… not shown: 438 named, 168 located, 36 dark in 23 contracts · add --all to list them
```

Each line ends with what backs it:

- `chain`: the value is in a Change List the header commits to.
- `hash`: the place was found by hashing a key the block shows, and the hash is the slot.
- `build`: the name comes from source that compiles to the code at that address.
- `dark`: nothing places the write. It is counted in the first line and the last, and never dropped.

A `logs` line counts standard events (`Transfer`, `Approval`, the ERC-1967 upgrade events, and the protocol's own ETH transfer logs) that were checked against the writes of their transaction.

Mainnet headers do not carry the commitment until the fork activates there. The same code then says so, and no line gets `chain`:

```console
$ ethm diff fixtures/blocks/mainnet-26743249-reth.json --tx 0 --layout fixtures/layouts/eip-8317/example-usdc-v2-2.json
mainnet block 26,743,249 tx 0 · 3 writes · named 0 (0%) located 3 (100%) dark 0 (0%) · UNVERIFIED: this pre-fork header commits to no Change List
0xa0b8…eb48  3 writes
  tx 0  allowed[0x9aae…fc51][0x55fe…44b8]?  → 1.157e77  hash
  tx 0  balanceAndBlacklistStates[0x55fe…44b8].balance?  → 45,965,654,751,453  hash
  tx 0  balanceAndBlacklistStates[0x55fe…44b8].blacklisted?  → false  hash
  tx 0  balanceAndBlacklistStates[0x9aae…fc51].balance?  → 0  hash
  tx 0  balanceAndBlacklistStates[0x9aae…fc51].blacklisted?  → false  hash
logs  1 Transfer matched their writes
```

The `?` after a name means a layout placed the value and nothing has proven the name yet: Sourcify holds only a partial match for USDC's implementation, and only an exact match earns `build`.

There is no network switch behind this. Trust is decided per block by what the bytes prove.

| Flag | Effect |
| --- | --- |
| `--tx <index or hash>` | Only one transaction |
| `--layout <file>` | Add an [EIP-8317](https://eips.ethereum.org/EIPS/eip-8317) Layout File. Its evidence is read from `<name>.envelope.json` beside it. Repeatable. |
| `--json` | One typed object with every Fact, never cut. Decoded integers are decimal strings; addresses, hashes, slots and raw words are `0x` hex. |
| `--max-chars <n>`, `--all` | The text cap (default 1,000 characters, under 400 tokens, and none for `inspect`), or no cap |
| `--strict[=unverified\|dark\|unnamed]` | Exit 3 when the scope has a value the header does not commit to (`unverified`, the default), a Dark Write (`dark`), or any write without a proven name, dark or located (`unnamed`). Each policy checks only its own question. |

Exit codes: 0 success, 1 a bug, 2 usage, 3 `--strict` failed, 4 a check failed (a header or who signed it, a Change List, a proof, a layout the chain contradicts, or `--check-slot`), 5 not available (a node, the data, or the daemon itself), 6 a handle that expired or that a reorg dropped.

A layout entry that a write or a live value shows wrong is taken out of the answer: its writes print as a place and a raw value, and no name or value read through it is shown. With `--json`, a failure is `"ok": false` with an `"error"` object on stdout. A failed `--strict` keeps `"data"` beside the error, and a failed check has none.

### Finding places without a layout

A write takes the place its account's own layout leads to, and else the one a hint gives. Failing both, the key search places it by hashing keys the block itself shows. On twelve mainnet blocks (12,913 storage writes) with no layout, 72.1% of writes get a place behind a checked hash, 21.4% sit at a fixed slot, and 6.6% get no place. With no layout and no hint, the twelve blocks take 1.9 s on one thread of an Apple M4 Pro and 0.33 s on all twelve cores. `cargo xtask bench` repeats the measurement.

The bounds of the search are counts, never time, so the same block gives the same bytes on every machine. [docs/format-v1.md](docs/format-v1.md) lists every bound, tie-break and byte, so a second decoder can be written from that page and give the same Stream hash. [tools/reference-decoder](tools/reference-decoder/README.md) is one, in Python and with no code from here: its own RLP, tries, key search and layout walk. CI compares every byte of the two on each block that is recorded whole.

### Recording a block

The fixture recorder runs the same checks on a live block before it writes anything:

```console
$ cargo xtask record --network hoodi --rpc https://ethereum-hoodi-rpc.publicnode.com --block 4318120
fixtures/blocks/hoodi-4318120-geth.json: 15.1 KB from Geth/v1.17.12-stable-d3ba1c85/linux-amd64/go1.25.14
header hashes to 0xd139c9879666af01079a2228d07816d7b28096b0d90118b1cb65fe7c784468d7
change list matches the header commitment 0xf544692fbbf8c9d1fc4c45696d0090a9bb49cefb3cb5dbec2ae9ce95a1df884b
```

It accepts the JSON that Geth, Nethermind and reth each serve for `eth_getBlockAccessList`, which differ in field names and zero padding, and reduces them to the bytes the header commits to. With `--prove <address> --slot <slot>` it records an `eth_getProof` answer and checks it against the state root.

### Recording a chain

`fixtures/chains/<name>/recording.json` lists questions. `cargo xtask record-chain <name>` asks them of a live node and keeps every byte that was served, so the same questions have the same answers later with no network. The new recording has to answer all of them before it takes the place of the old one:

```sh
cargo xtask record-chain hoodi-upgrade
```

`cargo xtask record-rpc` does the same for what `ethm-providers` asks nodes, Sourcify and ENS. Its recordings are in `fixtures/rpc`, packed with gzip (`gunzip -c` shows one), and the questions are the ones the tests ask. With `--check` it writes nothing and only holds today's answers to what is known of them:

```sh
cargo xtask record-rpc --check
```

## Make a registry

Without one, `ethm` asks Sourcify about each contract you name, and a whole block has no names. When a contract you name is from before compilers gave storage layouts, as USDT and WETH are, `ethm` runs its public getters to see which slot each returns, and names those with the grade `getter`. [ADR 0013](docs/adr/0013-a-contract-nothing-describes-is-asked-for-its-own-getters.md) has the limits. With `--registry` it takes them from a **Registry**: a directory of plain files, on your disk or on any static web server. `ethm` checks every file it takes against one hash, the root of a **Snapshot**.

```sh
ethm show latest --writes --registry <directory>
ethm show latest --writes --registry https://<host> --registry-root <hash>
ethm daemon status      # which snapshot is in use, and whether its grades are
```

The hash says that nothing was changed on the way. It does not say that whoever made the registry was honest, so for a URL you give the root, from someone you trust. Without it, a name from there is shown with no grade, its proxy rules are not used, and verified source comes first. Plain `http://` works for this machine alone.

`ethm-registry` is a program of its own that makes one. It writes into the directory `--tree` names, `registry` when there is none. `ingest` turns verified source into layouts. It reads Sourcify's [Parquet export](https://docs.sourcify.dev/docs/repository/download-dataset/) or saved answers of its API. Two contracts here have the same code and different sources, so the one entry on which their layouts differ gets no grade:

```console
$ ethm-registry ingest --export fixtures/sourcify-export --answers fixtures/chains/hoodi-fork/sources
3 layouts of exact matches, 5 of partial ones, 8 of them new
  1 left out: the compiler gave no storage layout this build can read
  twins for 0xbd6b1f5bec44715b4157883459a9f9e11e226582fb795679be84c6a7fb7c5119: no grade for _report
2 layouts of exact matches, 0 of partial ones, 2 of them new
```

`probe` makes a layout from a contract's own getters, for code no compiler gave one for. A function that computes its answer names no slot, and stETH has nothing else:

```console
$ ethm-registry probe --rpc fixture:fixtures/chains/mainnet-legacy --plan fixtures/chains/mainnet-legacy/recording.json
mainnet at block 26745932
0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2  layout 0x0f40584710b829c2afa1cd88537cf59e4e681d2e29919416969c8c4c183712c5
  for code 0xd0a06b12ac47863b5c7be4185c2deaad1c61557033f56c7d4ea74429cbb25e23, getter grade: balanceOf, allowance, decimals
  not totalSupply: it reads more than storage
0xdAC17F958D2ee523a2206206994597C13D831ec7  layout 0xa7bb7bac8e3d05eaf970f6864fdf1d1cf825c932af4a41648fcddb5d5cd85bb0
  for code 0xb44fb4e949d0f78f87f79ee46428f23a2a5713ce6fc6e0beb3dda78c2ac1ea55, getter grade: balanceOf, totalSupply, owner, decimals
  not paused: no slot it reads comes back unchanged, so it computes its answer (slots read: 1, accounts: 1)
  not deprecated: no slot it reads comes back unchanged, so it computes its answer (slots read: 1, accounts: 1)
0x6B175474E89094C44Da98b954EedeAC495271d0F  layout 0x1c5f101e2fec7c736e8231be31b2303ea872e76ebccc22c281625aa80684f4f9
  for code 0x4e36f96ee1667a663dfaac57c4d185a0e369a3a217e0079d49620f34f85d1ac7, getter grade: balanceOf, totalSupply, nonces
0xae7ab96520DE3A18E5e111B5EaAb095312D7fE84  no layout: every function is only a View
  not balanceOf: no slot it reads comes back unchanged, so it computes its answer (slots read: 8, accounts: 4)
  not sharesOf: it gives no answer after any change of another slot it reads
```

`check-names` holds the layouts of the tree against those getters. Two mappings of balances look the same from outside, so a wrong name can agree with every write. The contract's own function of that name says which slot it is. When it is another one, the entry loses its grade and the job exits 4:

```console
$ ethm-registry check-names --rpc fixture:fixtures/chains/mainnet-legacy --plan fixtures/chains/mainnet-legacy/recording.json
mainnet at block 26745932
0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2  layout 0x0f40584710b829c2afa1cd88537cf59e4e681d2e29919416969c8c4c183712c5
  balanceOf: what balanceOf(address) returns
  allowance: what allowance(address,address) returns
  decimals: what decimals() returns
0xdAC17F958D2ee523a2206206994597C13D831ec7  layout 0xa7bb7bac8e3d05eaf970f6864fdf1d1cf825c932af4a41648fcddb5d5cd85bb0
  balanceOf: what balanceOf(address) returns
  totalSupply: what totalSupply() returns
  owner: what owner() returns
  decimals: what decimals() returns
0x6B175474E89094C44Da98b954EedeAC495271d0F  layout 0x1c5f101e2fec7c736e8231be31b2303ea872e76ebccc22c281625aa80684f4f9
  balanceOf: what balanceOf(address) returns
  totalSupply: what totalSupply() returns
  nonces: what nonces(address) returns
0xae7ab96520DE3A18E5e111B5EaAb095312D7fE84  the tree has no layout for its code
```

`gate` tests a layout that somebody wrote by hand, or a program did, on real writes. When it passes, it is added with the grade `tested`. Nothing the file says of itself counts, and a plain number or an address counts for nothing: it agrees with nearly every write, so a file of one number for each slot would explain all of them. A block counts once, however often it is given. An entry needs 20 writes in 5 blocks that could have shown it wrong. This layout was made to pass:

```console
$ ethm-registry gate --network hoodi --rpc fixture:fixtures/chains/hoodi-upgrade --contract 0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d --from 4317225 --to 4317229 --layout fixtures/mutants/registry/hoodi-proxy-every-slot-a-number.json
layout 0xb6f0fd5dab6decb68c3f613f37795c711ec8328e76fd243a5f68b40b48cf813e for code 0x51be04d40ea26d4583bdf6c997b24bcac3ed87526643a1c097adedd871a954a6
  no grade: config, 0 of 1 writes could have shown it wrong
  no grade: flags, 0 of 1 writes could have shown it wrong
  no grade: slot51, 0 of 1 writes could have shown it wrong
  rejected: `slot51` is no name: say what the slot is for, or leave it out
  rejected: none of the 3 writes it explains could have shown it wrong: plain numbers, raw bytes and addresses agree with nearly every write
error: the layout does not pass, for 2 reasons
```

In a pull request, run it with `--check`, which writes nothing. It exits 0 or 4. [ADR 0012](docs/adr/0012-a-layout-earns-tested-only-from-writes-that-could-have-shown-it-wrong.md) has the rule.

`archive` keeps each block with its Change List, which nodes drop after about a day and a half. It runs until it is stopped, and asks again for every block it misses. `--fallback-bal-rpc` names a second node for those. `compare` holds two archives that were filled apart against each other. A long round says on stderr how far it is. These are the blocks around the fork on Hoodi. The first of them commits to nothing:

```console
$ ethm-registry archive --network hoodi --rpc fixture:fixtures/chains/hoodi-fork --from 4219716 --once
  kept 4219716 0x553c36f941bb091b72634d1bdb723ab0ce5e22e8d6c49c0a03268441e45936a8 from recording hoodi-fork: 8 hints, UNVERIFIED: the header commits to no change list
  kept 4219717 0x1ce1785636f6cdaaf0daf4a5e5e8a0103b7dfc91b5d89f3683d809c3fb82aa35 from recording hoodi-fork: 0 hints
  kept 4219718 0x52b367e664936854347091aee7660d38a899b0e8ef91cd6436c46ae44e66a854 from recording hoodi-fork: 2 hints
hoodi 4219716-4219718: 3 of 3 blocks, 0 behind the head, headers checked
```

`collect-hints` runs the transactions of a block again for the keys that are in no log and no calldata. It needs a node that answers `debug_traceTransaction` with a JavaScript tracer, and `--trace-rpc` names one. The node only says what was hashed. Each hash is made again here, and one that does not give a written slot is dropped:

```console
$ ethm-registry collect-hints --network hoodi --rpc fixture:fixtures/chains/hoodi-upgrade --block 4317227
block 4317227 0x8e95616529b9940f134b2f9e2a87a88a7c408b6e4137819619f915b67438333c: 9 of 12 slots found in 6 runs from recording hoodi-upgrade
```

`snapshot` puts all of it under one hash. That includes the **Recipes**: 32 files that say how a protocol or a library makes its slots, such as a position of a Uniswap pool. `snapshot` adds those of the build when the tree has no `recipes` directory. `score` then counts how much of a block can be read with that snapshot. **Dark Writes** come first: with all of the help, nothing proven explains them. Then each share of writes with a place has the help of those before it. A write to a small slot number has a place there and is still dark, for a small number proves nothing:

```console
$ ethm-registry snapshot
snapshot 1 0x98acec26df6acbd15a3b98447819f61e20f8f0467ed345d358ab59088f940616
  blocks           3 files  0xed6dd917b97b68db23bb6e7694ff7419693f8b57b02e23514310c660b9255eba
  envelopes       11 files  0xbbde4bc0f8f15e6ba4bbb020f989600103cefe7e6bc8e86272022eb1ae60297a
  hints           18 files  0xbaf43ed494efc6d2adde31fb8cee94e34687b457ca012d710b696bbf9920376d
  layouts         13 files  0x3925e1f9790ce01bb9d30cd366f0d0334ab56013dc477e7030435657b852ba0c
  recipes         32 files  0xe9a5bd47217975fde6c287388c31a4d3f0c5458e29e93196e555cdc805196600
  rules            1 files  0x3e6abacd206a589ea097200d3dac812a01f1e6dbad3d38cb127dfdcb19976fd1
$ ethm-registry score --network hoodi --rpc fixture:fixtures/chains/hoodi-fork --block 4219716 --block 4219718
chain 560048 block 4219716 0x553c36f941bb091b72634d1bdb723ab0ce5e22e8d6c49c0a03268441e45936a8
  12 writes  dark 4 (33.3%)  generic 100.0%  +bytecode 100.0%  +recipes 100.0%  +hints 100.0%
  named (unverified) 33.3% (build 4, getter 0, tested 0)
  snapshot 1 0x98acec26df6acbd15a3b98447819f61e20f8f0467ed345d358ab59088f940616
  stream 0x55255c71b47605bd01971014ce007f3ead221be31f19ac90df0e5cdeff90f3b8
chain 560048 block 4219718 0x52b367e664936854347091aee7660d38a899b0e8ef91cd6436c46ae44e66a854
  5 writes  dark 3 (60.0%)  generic 100.0%  +bytecode 100.0%  +recipes 100.0%  +hints 100.0%
  named and checked 40.0% (build 2, getter 0, tested 0)
  snapshot 1 0x98acec26df6acbd15a3b98447819f61e20f8f0467ed345d358ab59088f940616
  stream 0x3b86be323980bd770e6f5108f036e3374b22b1992c689a55e2788ef8072422bb
all 2 blocks
  17 writes  dark 7 (41.2%)  generic 100.0%  +bytecode 100.0%  +recipes 100.0%  +hints 100.0%
most unnamed writes, 5 of 5
      4  0x000F3df6D732807Ef1319fB7B8bB8522d0Beac02  code 0xf57acd40259872606d76197ef052f3d35588dadf919ee1f0e3cb9b62d3f4b02c
      3  0x55555555555556AcFf9C332Ed151758858bd7a26  code 0xc3ea4e65862db12437562713bbbe065d269a209df83b99cdeed9b52e79ca3f54
      2  0x0000F90827F1C53a10cb7A02335B175320002935  code 0x6e49e66782037c0555897870e29fa5e552daf4719552131a0abce779daec0a5d
      1  0xfD191445EF1a3491Df1943bd08306d856a316143  code 0x31d8566db9d714688f3f0d3b02664ec44d04947fbfcceea9d4fa936ae4808dd3
      1  0x970655D215d16B5f1be23B805Ee49649f85A5A49  code 0x90e6f374551a5549413d9724531299110e55ecf3bd1dfcbd49d63c903125ed10
$ ethm-registry score --network hoodi --rpc fixture:fixtures/chains/hoodi-upgrade --block 4317227
chain 560048 block 4317227 0x8e95616529b9940f134b2f9e2a87a88a7c408b6e4137819619f915b67438333c
  34 writes  dark 13 (38.2%)  generic 64.7%  +bytecode 64.7%  +recipes 82.4%  +hints 100.0%
  named and checked 0.0% (build 0, getter 0, tested 0)
  10 accounts could not be read
  snapshot 1 0x98acec26df6acbd15a3b98447819f61e20f8f0467ed345d358ab59088f940616
  stream 0x9c278ffca2f21c6eca5ff076cb411995446ee42980be764c24c75d091623a5c1
most unnamed writes, 10 of 10
      9  0x2B8Be56d335A03aDedE334aFC42e7A1Cb4Ed1C70  code not read
      9  0x1C87Bd84A7bfF6912e400F9dd30F978559cD9804  code 0x2df7767cb1a38c9d419d4bf7ec3f4fcfb3d5c1822a5740a7fd4521f15a8b1fa5
      4  0x3cbb0D8A74Ed7f677C3Ef3D22e4001E84e33137f  code 0xc5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470
      2  0x000F3df6D732807Ef1319fB7B8bB8522d0Beac02  code not read
      2  0x219d33E6FCD0c8cdbc12b10205592F286D458a33  code not read
      2  0x55555555555556AcFf9C332Ed151758858bd7a26  code not read
      2  0x5572728E36b5510010Ade1DB6bBAEa1c402411cc  code not read
      2  0xed9E025fC3fd4Ab704378FF5486b596F00dbef1B  code not read
      1  0x0000F90827F1C53a10cb7A02335B175320002935  code not read
      1  0x9f26DbA920A03F04359D96445e8189ee641Db7F5  code not read
```

`ethm inspect`, `show --writes`, `tail` and `diff` use the recipes and the hints of the registry you give them, and mark a place that comes from one with `(hint)`.

`gate`, `score` and `check-names` on a block more than a few minutes old read state from then. A public node refuses that, and the job stops at once with exit 5: give it `--rpc <archive-node>`, and `--bal-rpc <bal-node>` when that node serves no Change Lists.

`score --keep` puts the rows into the tree, and `probe --worst 20` starts with the contracts that would name the most. `snapshot --verify` checks a whole tree with no network. All of them exit 4 when a check fails and 5 when something is not available. [ADR 0009](docs/adr/0009-a-registry-is-a-tree-of-files-under-one-hash.md) has the reasons, and [ADR 0011](docs/adr/0011-a-recipe-is-data-that-makes-key-hints.md) those for recipes and traces.

## Crates

A crate depends only on crates below it. `ethm-wasm` binds the bottom two.

| Crate | Owns | State |
| --- | --- | --- |
| `ethm-cli` | The `ethm` binary: arguments, text, JSON, skills, MCP | The nine commands, `skills`, `daemon` and `mcp` |
| `ethm-daemon` | The warm process: sessions, handles, baselines, the head and reorg feed of each chain | All of it, on a Unix socket |
| `ethm-query` | What a question is answered: targets, ABIs, events, reverts, units, the Trust Badge, and every proven answer | All nine commands, by what a node says and from checked state |
| `ethm-registry` | The registry of layouts, envelopes, recipes, hints, blocks and rows, and the `ethm-registry` binary that makes it | All of it |
| `ethm-views` | Local runs of read functions, Read Sets, attribution | All of it, and layouts made from getters |
| `ethm-state` | Backends, trusted headers, the slot journal, code identity | A live and a recorded backend, a light client, six proxy patterns |
| `ethm-providers` | What is asked of nodes, ABI repositories, ENS and history, and the transport for it. What it returns is told and not checked, so it links no crate that checks | One transport for nodes, beacon nodes, Sourcify and registries |
| `ethm-core` | Input checks, key search, Facts, canonical bytes | Checks, key search (profile 1), Facts, canonical bytes, log cross-check |
| `ethm-eip8317` | The layout format, slot formulas, decoding, the envelope | Parse, locate, decode, compose, envelope |
| `ethm-wasm` | Bindings in JavaScript for the two crates above it | Every check and the whole decoder, for blocks and simulations |

`ethm-core` and `ethm-eip8317` are `no_std`, hold no state and never touch a network, a clock or the EVM, so the same decoder runs in a terminal and in a wallet.

## Build and check

Rust 1.95 is pinned in `rust-toolchain.toml`, with both cross targets.

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --locked -p ethm-eip8317 -p ethm-core --target thumbv7em-none-eabihf
cargo xtask wasm-size
cargo xtask wasm-test
cargo xtask guardrails
python3 tools/reference-decoder/verify.py   # its README has the two builds and the packages it needs
```

`cargo xtask wasm-size` fails when the module grows over its limit, raw or gzipped. `cargo xtask wasm-test` needs Node, and fails when the module gives one byte that the native build does not.

Two more measure, and CI runs neither. `cargo xtask bench-live` asks each question of the public nodes of mainnet, Base, Arbitrum and Optimism, a first time and again, and prints a table with what one round trip to each takes: most of an answer is that. It takes about three minutes, or one with `--chain mainnet`. `cargo xtask bench-state` times a warm daemon on a recording.

`cargo xtask guardrails` checks what a compiler cannot: the layer rule, that `ethm-providers` links no kernel crate, that the pure crates link no async runtime, EVM or network client, that every stored mutant in `fixtures/mutants` is still caught, that every example in this file and in the embedded skills is what the binary prints today, and that default answers stay under 400 tokens by a real tokenizer. A stored mutant is an input, or a line of the source, with one thing wrong that a check must refuse: a flipped byte in a header, a Change List, a transaction, a receipt or a proof node, a stream that lost a Dark Write, a Layout File with a member moved inside its slot, an example with one digit changed, a text cap raised until the answers leave the token budget, a snapshot with one digit of a root changed, a header from after the fork with no commitment, a Read Set that forgets the block time, or a gateway of a contract that is asked on this machine.

## Fixtures

`fixtures/blocks` holds live blocks exactly as a node served them: the header, the Change List, the transactions and the receipts.

| Fixture | Client | Change List |
| --- | --- | --- |
| `hoodi-4318120-geth.json` | Geth 1.17.12 | Matches the header commitment |
| `hoodi-4318120-nethermind.json` | Nethermind 2.3.0 | Matches the same commitment from a different JSON shape |
| `sepolia-12443005-geth.json` | Geth 1.17.12 | Matches the header commitment |
| `mainnet-26743249-reth.json` | reth 2.12.1 | Unverified: the header has no commitment yet |

`fixtures/chains` holds stretches of live chains that `--rpc fixture:<directory>` reads: a Hoodi proxy from its creation to an upgrade in the middle of a block, seven whole Hoodi blocks in which a token balance moves, a beacon proxy and a Safe on Sepolia, an ENS name on mainnet and one on Sepolia, whose headers commit to Change Lists, four mainnet tokens from before compilers gave storage layouts, and the three blocks around the fork on Hoodi. The Change List of the last block before that fork is the one part no node served: none has it any more, so `cargo xtask record-chain hoodi-fork` rebuilds it from a trace of the block, after the same steps gave every change that a later block's served list has. `fixtures/light-client` holds what a Hoodi beacon node served to a light client.

`fixtures/rpc` holds what nodes, Sourcify, a signature database and an ENS gateway answered to the questions in `crates/ethm-providers/tests/questions` and `crates/ethm-query/tests/questions`. `--rpc fixture:<file>` answers from one what a node says. `fixtures/artifacts` holds one small contract and its library built by Foundry, by Hardhat 2 and by Hardhat 3, and a proxy as OpenZeppelin publishes it, with the code each has once deployed. `upgrade` in it is a whole Foundry project, and two recordings in `fixtures/rpc` are what Anvil said of it before its upgrade and after.

`fixtures/proofs` holds two `eth_getProof` answers with their headers: an account with two of its slots, and an account that does not exist.

`fixtures/sourcify-export` holds rows of Sourcify's Parquet export for nine contracts, among them two with the same code and different sources.

`fixtures/layouts/eip-8317` holds the example files of EIP-8317 verbatim. `fixtures/layouts/sourcify` holds the compiler's layout of two Sepolia contracts whose source is an exact match on Sourcify, converted to EIP-8317. The `.envelope.json` beside a Layout File is its evidence.

## Design

- [docs/format-v1.md](docs/format-v1.md) is the frozen Stream format: the search profile and the canonical bytes.
- [docs/adr/](docs/adr/) records the decisions that are hard to reverse, each with what was turned down.
- [CODING_STANDARDS.md](CODING_STANDARDS.md) holds the judgement calls for authors and reviewers.
- [AGENTS.md](AGENTS.md) is the working guide for coding agents.

## License

[MIT](LICENSE)
