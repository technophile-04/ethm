// SPDX-License-Identifier: MIT
pragma solidity 0.8.30;

/// Functions that look like getters of a slot, each with state in which it
/// returns that slot unchanged for almost any value. Only `guarded` is one.
///
/// `getters.hex` is the runtime code:
/// solc 0.8.30 --bin-runtime --optimize --no-cbor-metadata getters.sol
contract Getters {
    uint256 total; // slot 0
    uint256 locked; // slot 1
    uint256 cap; // slot 2
    uint256 floor; // slot 3
    uint256 assets; // slot 4
    uint256 supply; // slot 5
    uint256 rate; // slot 6
    mapping(address => uint256) shares; // slot 7
    address owner; // slot 8
    bool paused; // slot 8, bit 160
    uint256 key; // slot 9
    uint256[] rounds; // slot 10
    uint256 current; // slot 11

    /// Checked arithmetic: it reverts when `locked` is the larger one.
    function available() external view returns (uint256) {
        return total - locked;
    }

    function capped() external view returns (uint256) {
        return total < cap ? total : cap;
    }

    function floored() external view returns (uint256) {
        return total > floor ? total : floor;
    }

    /// `convertToAssets(balanceOf(holder))` of an ERC-4626 vault.
    function assetsOf(address holder) external view returns (uint256) {
        return mulDiv(shares[holder], assets + 1, supply + 1);
    }

    function rebased(address holder) external view returns (uint256) {
        return shares[holder] * rate;
    }

    /// One value stands for "not set".
    function defaulted() external view returns (uint256) {
        return total == 0 ? 1 ether : total;
    }

    /// Another slot says which one is returned.
    function latest() external view returns (uint256) {
        return rounds[current];
    }

    /// It answers for one value of `key` only, so no other one says anything.
    function keyed() external view returns (uint256) {
        require(key == 77);
        return total;
    }

    /// The flag decides whether it answers, and never what.
    function guarded() external view returns (uint256) {
        require(!paused);
        return total;
    }

    /// The product has 512 bits, as in OpenZeppelin's `Math`.
    function mulDiv(uint256 x, uint256 y, uint256 d) private pure returns (uint256 result) {
        unchecked {
            uint256 low = x * y;
            uint256 high;
            assembly {
                let mm := mulmod(x, y, not(0))
                high := sub(sub(mm, low), lt(mm, low))
            }
            if (high == 0) return low / d;
            require(d > high);
            uint256 rest = mulmod(x, y, d);
            assembly {
                high := sub(high, gt(rest, low))
                low := sub(low, rest)
            }
            uint256 twos = d & (0 - d);
            assembly {
                d := div(d, twos)
                low := div(low, twos)
                twos := add(div(sub(0, twos), twos), 1)
            }
            low |= high * twos;
            uint256 inverse = (3 * d) ^ 2;
            for (uint256 i = 0; i < 6; i++) inverse *= 2 - d * inverse;
            result = low * inverse;
        }
    }
}
