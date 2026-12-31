"""Format 1 Slot Paths, in the same shape as their RLP."""

from wire import digest, rlp

MOD = 1 << 256
SPAN = 1 << 24
FIXED = 1 << 32
ROLES = ("implementation", "admin", "beacon")
NAMESPACES = {
    "ERC20": [0, 1],
    "ERC721": [2, 3, 4, 5],
    "ERC1155": [0, 1],
    "AccessControl": [0],
    "Nonces": [0],
    "ERC721Enumerable": [0, 1, 3],
    "ERC4626": [0],
    "Votes": [0, 1],
    "Ownable": [],
    "Ownable2Step": [],
    "Pausable": [],
    "ReentrancyGuard": [],
    "Initializable": [],
    "EIP712": [],
}
PLAIN = ["org.zeppelinos.proxy." + s for s in ("implementation", "admin", "owner")] + [
    "diamond.standard.diamond.storage"
]


def word(x):
    return x.to_bytes(32, "big")


def hashed(data):
    return int.from_bytes(digest(data), "big")


def root_slot(root):
    kind, x = root
    if kind == 0:
        return x
    if kind == 1:
        return hashed(("eip1967.proxy." + ROLES[x]).encode()) - 1
    if kind == 2:
        return hashed(word(hashed(x.encode()) - 1)) & ~255
    if kind == 3:
        return hashed(x.encode())
    raise ValueError("unknown root")


def position(path):
    root, steps = path
    n = root_slot(root)
    for step in steps:
        if step[0] == 1:
            n = hashed(word(n))
        elif step[0] == 2:
            n = (n + step[1]) % MOD
        else:
            _, key, [encoding], [order] = step
            if encoding == 2:
                key = digest(key)
            n = hashed(word(n) + key if order else key + word(n))
    return n


def offset(path, n):
    if not n:
        return path
    root, steps = path
    if not steps and root[0] == 0:
        return fixed((root[1] + n) % MOD)
    if steps and steps[-1][0] == 2:
        return offset((root, steps[:-1]), (steps[-1][1] + n) % MOD)
    return root, steps + [(2, n)]


def fixed(slot):
    return (0, slot), []


def rank(path):
    return len(path[1]), rlp(path)


def located(path):
    return bool(path and (path[0][0] or any(s[0] != 2 for s in path[1])))


ROOTS = (
    [(1, i) for i in range(3)]
    + [(2, "openzeppelin.storage." + s) for s in NAMESPACES]
    + [(3, s) for s in PLAIN]
)
NAMES = [
    offset((root, []), n)
    for root in ROOTS
    if root[0] == 2
    for n in NAMESPACES[root[1].split(".")[-1]]
]


def hint_path(data):
    """Read the spec's tagged tuples with hex strings for byte strings."""
    (tag, value), steps = data
    if tag in (0, 1):
        value = int(value, 0) if isinstance(value, str) else value
        if not 0 <= value < (MOD if tag == 0 else 3):
            raise ValueError("invalid hint root")
    elif tag not in (2, 3) or not isinstance(value, str):
        raise ValueError("invalid hint root")
    path = (tag, value), []
    for step in steps:
        match step:
            case [0, key, [encoding], [order]] if encoding in (0, 1, 2) and order in (
                0,
                1,
            ):
                data = bytes.fromhex(key.removeprefix("0x"))
                if not encoding and len(data) != 32:
                    raise ValueError("invalid word key")
                path[1].append((0, data, [encoding], [order]))
            case [1]:
                path[1].append((1,))
            case [2, delta]:
                n = int(delta, 0) if isinstance(delta, str) else delta
                if (
                    not 0 < n < MOD
                    or min(n, MOD - n) >= FIXED
                    or (not path[1] and tag == 0)
                    or (path[1] and path[1][-1][0] == 2)
                ):
                    raise ValueError("invalid hint offset")
                path[1].append((2, n))
            case _:
                raise ValueError("invalid hint step")
    if not located(path):
        raise ValueError("Key Hint needs a hashing step")
    return path
