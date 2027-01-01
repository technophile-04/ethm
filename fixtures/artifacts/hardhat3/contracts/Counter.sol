// SPDX-License-Identifier: MIT
pragma solidity 0.8.30;

contract Counter {
    address public owner;
    uint256 public count;

    error NotOwner(address caller);
    event Added(address indexed by, uint256 amount);

    modifier onlyOwner() {
        if (msg.sender != owner) revert NotOwner(msg.sender);
        _;
    }

    /// Once, by whoever deploys the proxy.
    function initialize(address owner_) external {
        require(owner == address(0), "initialized");
        owner = owner_;
    }

    /// Adds an amount to the count.
    function add(uint256 amount) external virtual onlyOwner {
        count += amount;
        emit Added(msg.sender, amount);
    }
}
