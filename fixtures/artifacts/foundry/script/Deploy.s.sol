// SPDX-License-Identifier: MIT
pragma solidity 0.8.30;

import {Vault} from "../src/Vault.sol";

interface Vm {
    function startBroadcast() external;
    function stopBroadcast() external;
}

contract Deploy {
    function run() external {
        Vm vm = Vm(address(uint160(uint256(keccak256("hevm cheat code")))));
        vm.startBroadcast();
        new Vault(msg.sender);
        vm.stopBroadcast();
    }
}
