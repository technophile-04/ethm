// SPDX-License-Identifier: MIT
pragma solidity 0.8.30;

import {CounterProxy} from "../src/CounterProxy.sol";
import {CounterV2} from "../src/CounterV2.sol";

interface Vm {
    function startBroadcast() external;
    function stopBroadcast() external;
}

contract Upgrade {
    function run(address proxy) external {
        Vm vm = Vm(address(uint160(uint256(keccak256("hevm cheat code")))));
        vm.startBroadcast();
        CounterV2 next = new CounterV2();
        CounterProxy(payable(proxy)).upgradeTo(address(next));
        CounterV2(proxy).setStep(2);
        vm.stopBroadcast();
    }
}
