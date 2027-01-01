// SPDX-License-Identifier: MIT
pragma solidity 0.8.30;

import {Counter} from "../src/Counter.sol";
import {CounterProxy} from "../src/CounterProxy.sol";

interface Vm {
    function startBroadcast() external;
    function stopBroadcast() external;
}

contract Deploy {
    function run() external {
        Vm vm = Vm(address(uint160(uint256(keccak256("hevm cheat code")))));
        vm.startBroadcast();
        Counter counter = new Counter();
        bytes memory data = abi.encodeCall(Counter.initialize, (msg.sender));
        CounterProxy proxy = new CounterProxy(address(counter), data);
        Counter(address(proxy)).add(5);
        vm.stopBroadcast();
    }
}
