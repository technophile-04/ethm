"""Records what a real Anvil fork answers to `ethm`, for the tests.

    python3 fixtures/dev-node/record.py <anvil-url> <ethm-binary> > fixtures/dev-node/anvil-weth.json

The node is a fresh fork of mainnet, such as `anvil --fork-url <url> --hardfork
prague`. This changes its state. Each phase holds the answers, as they were
served, to everything the commands asked for then.
"""

import json
import os
import subprocess
import sys
import tempfile
import threading
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

NODE, ETHM = sys.argv[1], os.path.abspath(sys.argv[2])
WETH = "0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2"
ACCOUNT = "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"
SUPPLY = ["why", WETH, "totalSupply()(uint256)"]
answers = {}
# The first phase asks as if the node were a real one, so that its proofs are
# recorded too. Only that one answer is not what the node said.
real_name = True


def send(calls):
    body = json.dumps(calls).encode()
    request = urllib.request.Request(NODE, body, {"content-type": "application/json"})
    return json.load(urllib.request.urlopen(request, timeout=120))


def ask(method, *params):
    return send({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})["result"]


class Recorder(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        calls = json.loads(self.rfile.read(int(self.headers["content-length"])))
        served = send(calls)
        pairs = zip(calls, served) if isinstance(calls, list) else [(calls, served)]
        for call, answer in pairs:
            kept = {key: answer[key] for key in ("result", "error") if key in answer}
            if call["method"] == "web3_clientVersion" and real_name:
                answer["result"] = "Geth/v1.17.0"
                continue
            answers[f"{call['method']} {json.dumps(call['params'], separators=(',', ':'))}"] = kept
        data = json.dumps(served).encode()
        self.send_response(200)
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


server = ThreadingHTTPServer(("127.0.0.1", 0), Recorder)
threading.Thread(target=server.serve_forever, daemon=True).start()
rpc = f"http://127.0.0.1:{server.server_port}"


def phase(name, commands):
    answers.clear()
    head = ask("eth_getBlockByNumber", "latest", False)
    # Each in a home of its own, for what one has read the next does not ask.
    for command in commands:
        with tempfile.TemporaryDirectory(dir="/tmp") as home:
            env = {"ETHM_HOME": home, "ETHM_RPC_MAINNET": rpc, "ETHM_BEACON_MAINNET": "none"}
            for args in [command, ["daemon", "stop"]]:
                subprocess.run([ETHM, *args], env=env, capture_output=True, check=False)
    if not answers:
        sys.exit(f"{ETHM} asked for nothing in the phase `{name}`")
    return {"name": name, "head": head["hash"], "answers": dict(sorted(answers.items()))}


ask("anvil_mine", "0x5")
phases = [phase("proofs", [["show", WETH]])]
real_name = False
commands = [["show", WETH], ["source", WETH], SUPPLY, ["tail"], ["diff", WETH, "--last", "1"]]
commands += [["why", WETH, "decimals()(uint8)"], ["show", "latest"]]
phases.append(phase("start", commands))
ask("eth_sendTransaction", {"from": ACCOUNT, "to": WETH, "value": hex(5 * 10**18), "data": "0xd0e30db0"})
phases.append(phase("a deposit was mined", commands))
ask("anvil_setStorageAt", WETH, "0x2", "0x" + "08".rjust(64, "0"))
phases.append(phase("a slot was set with no block", commands))
print(json.dumps({"client": ask("web3_clientVersion"), "phases": phases}, indent=1))
