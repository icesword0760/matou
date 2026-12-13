"""Run only an installed test CLI and its package against one loopback port."""
import json
from pathlib import Path


def sandbox(binary, root, port, bundle=None):
    bundle = bundle or binary.parent
    assert bundle.is_relative_to(Path.home() / ".nvm/versions/node")
    home = Path.home().resolve()
    assert binary.is_relative_to(home / ".nvm/versions/node")
    quote = lambda path: json.dumps(str(path))
    policy = f'''(version 1)(allow default)(deny network*)
        (allow network-outbound (remote ip "localhost:{port}"))
        (deny mach-lookup (global-name "com.apple.securityd"))
        (deny file-read* (subpath {quote(home)}))
        (allow file-read* (literal {quote(binary)}) (subpath {quote(bundle)}) (subpath {quote(root)}))
        (deny file-write*)(allow file-write* (subpath {quote(root)})(literal "/dev/null"))'''
    for parent in set(root.parents) | set(bundle.parents) | set(binary.parents):
        policy += f"(allow file-read-metadata (literal {quote(parent)}))"
    return ["/usr/bin/sandbox-exec", "-p", policy, binary]
