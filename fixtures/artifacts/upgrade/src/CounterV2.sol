// SPDX-License-Identifier: MIT
pragma solidity 0.8.30;

import {Counter} from "./Counter.sol";

contract CounterV2 is Counter {
    uint256 public step;

    event Stepped(uint256 step);

    /// Adds an amount and one step more.
    function add(uint256 amount) external override onlyOwner {
        count += amount + step;
        emit Added(msg.sender, amount + step);
    }

    /// Adds an amount so many times.
    function add(uint256 amount, uint256 times) external onlyOwner {
        count += amount * times;
        emit Added(msg.sender, amount * times);
    }

    function setStep(uint256 step_) external onlyOwner {
        step = step_;
        emit Stepped(step_);
    }
}
