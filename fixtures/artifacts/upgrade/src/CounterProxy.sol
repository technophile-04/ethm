// SPDX-License-Identifier: MIT
pragma solidity 0.8.30;

/// Runs the code whose address is in the slot of ERC-1967.
contract CounterProxy {
    bytes32 private constant IMPLEMENTATION = bytes32(uint256(keccak256("eip1967.proxy.implementation")) - 1);
    bytes32 private constant ADMIN = bytes32(uint256(keccak256("eip1967.proxy.admin")) - 1);

    event Upgraded(address indexed implementation);

    constructor(address implementation, bytes memory data) {
        _store(ADMIN, msg.sender);
        _upgrade(implementation);
        (bool done,) = implementation.delegatecall(data);
        require(done, "not initialized");
    }

    function upgradeTo(address implementation) external {
        require(msg.sender == _load(ADMIN), "not the admin");
        _upgrade(implementation);
    }

    fallback() external payable {
        address implementation = _load(IMPLEMENTATION);
        assembly {
            calldatacopy(0, 0, calldatasize())
            let done := delegatecall(gas(), implementation, 0, calldatasize(), 0, 0)
            returndatacopy(0, 0, returndatasize())
            switch done
            case 0 { revert(0, returndatasize()) }
            default { return(0, returndatasize()) }
        }
    }

    function _upgrade(address implementation) private {
        _store(IMPLEMENTATION, implementation);
        emit Upgraded(implementation);
    }

    function _load(bytes32 slot) private view returns (address value) {
        assembly {
            value := sload(slot)
        }
    }

    function _store(bytes32 slot, address value) private {
        assembly {
            sstore(slot, value)
        }
    }
}
