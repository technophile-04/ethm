"""Checks in receipt order. Log positions start over in each receipt."""

from collections import defaultdict

from paths import PLAIN, fixed, position, root_slot, word
from wire import digest

SIGNATURES = {
    digest(name.encode()): tag
    for tag, name in [
        (0, "Transfer(address,address,uint256)"),
        (2, "Approval(address,address,uint256)"),
        (4, "Upgraded(address)"),
        (5, "AdminChanged(address,address)"),
        (6, "BeaconUpgraded(address)"),
    ]
}
UPGRADES = {4 + i: {root_slot((1, i))} for i in range(3)}
for i in range(2):
    UPGRADES[4 + i].add(root_slot((3, PLAIN[i])))


def event(a, topics, data):
    tag = SIGNATURES.get(topics[0]) if topics else None
    if tag in (0, 2):
        if len(topics) == 4:
            tag += 1
        elif len(topics) != 3 or len(data) != 32:
            return None
    elif tag == 5:
        if len(topics) != 1 or len(data) != 64:
            return None
    elif tag is None or len(topics) != 2:
        return None
    if a == b"\xff" * 19 + b"\xfe":
        return 7 if tag == 0 else None
    return tag


def keys(path):
    if path and all(s[0] == 2 or (s[0] == 0 and s[2] == [0]) for s in path[1]):
        return tuple(s[1] for s in path[1] if s[0] == 0)
    return ()


def checks(block, paths):
    templates = defaultdict(list)
    for (_, a, _), path in paths.items():
        if keys(path):
            templates[a, len(keys(path))].append(path)

    def answer(i, a, writes, options):
        matched = {s for s in writes if keys(paths[i, a, s]) in options}
        if matched:
            return matched
        candidates = set()
        for option in options:
            for order in (0, 1):
                steps = [(0, k, [0], [order]) for k in option]
                for j in range(64):
                    candidates.add(position((fixed(j)[0], steps)))
            for root, steps in templates[a, len(option)]:
                values = iter(option)
                candidates.add(
                    position(
                        (
                            root,
                            [
                                (0, next(values), *s[2:]) if s[0] == 0 else s
                                for s in steps
                            ],
                        )
                    )
                )
        touched = candidates & block.touched[a]
        return {min(touched)} if touched else set()

    result = []
    logged = set()
    for i, events in block.events.items():
        for j, (a, topics, data) in enumerate(events):
            tag = event(a, topics, data)
            if tag is None:
                continue
            writes = block.writes[i, a]
            slots = set()
            if tag == 7:
                matched = all(t[-20:] in block.accounts for t in topics[1:])
            elif tag in UPGRADES:
                logged.add((i, a, tag))
                slots = writes & UPGRADES[tag]
                matched = bool(slots)
            else:
                if tag == 0:
                    places = [[(k,)] for k in topics[1:] if k != word(0)]
                elif tag == 2:
                    places = [[tuple(topics[1:]), tuple(topics[1:][::-1])]]
                elif tag == 3 and topics[2] == word(0):
                    places = []
                else:
                    places = [[(topics[3],)]]
                matched = bool(places) or tag == 3
                for options in places:
                    found = answer(i, a, writes, options)
                    slots.update(found)
                    matched &= bool(found)
                if not matched and any(paths[i, a, s] is None for s in writes):
                    continue
            result.append([i, a, [tag], [j], [int(not matched)], sorted(slots)])
    for (i, a), writes in block.writes.items():
        for tag, expected in UPGRADES.items():
            if expected & writes and (i, a, tag) not in logged:
                result.append([i, a, [tag], [], [2], sorted(expected & writes)])
    return sorted(result, key=lambda x: (x[0], not x[3], x[3], x[1], x[2]))
