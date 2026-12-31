// SPDX-License-Identifier: MIT
pragma solidity 0.8.30;

library Shares {
    function half(uint256 amount) external pure returns (uint256) {
        return amount / 2;
    }
}

contract Vault {
    address public immutable keeper;
    uint256 public immutable opened;
    uint256 public total;

    error NotKeeper(address caller);
    event Added(address indexed by, uint256 amount);

    constructor(address keeper_) {
        keeper = keeper_;
        opened = block.timestamp;
    }

    function add(uint256 amount) external {
        if (msg.sender != keeper) revert NotKeeper(msg.sender);
        total += Shares.half(amount);
        emit Added(msg.sender, amount);
    }
}
