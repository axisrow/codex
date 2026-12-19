"""Probe stdio initialize with a valid ID in disposable, credential-free homes.

python3 scripts/repro_installation_id.py /path/to/codex-app-server
python3 scripts/repro_installation_id.py --seatbelt codex app-server
"""

import argparse
import asyncio
import json
import os
import shutil
import tempfile
from pathlib import Path


async def initialize(proc):
    request = {
        "id": 1,
        "method": "initialize",
        "params": {"clientInfo": {"name": "id-repro", "version": "1"}},
    }
    proc.stdin.write((json.dumps(request) + "\n").encode())
    # EOF closes the transport and can drop an outstanding response.
    async for line in proc.stdout:
        message = json.loads(line)
        if message.get("id") == 1 and ("result" in message or "error" in message):
            return "result" in message
    return False


async def probe(command, base, restricted, seatbelt):
    home = base / ".codex"
    home.mkdir(parents=True)
    path = home / "installation_id"
    value = "00000000-0000-4000-8000-000000000001"
    path.write_text(value)
    mode = 0o400 if restricted and not seatbelt else 0o644
    path.chmod(mode)
    if seatbelt:
        profile = "(version 1)(allow default)(deny network*)"
        if restricted:
            profile += f"(deny file-write* (literal {json.dumps(str(path))}))"
        command = ["/usr/bin/sandbox-exec", "-p", profile, *command]
    with tempfile.TemporaryFile() as errors:
        proc = await asyncio.create_subprocess_exec(
            *command,
            "-c",
            "analytics.enabled=false",
            "-c",
            'cli_auth_credentials_store="file"',
            cwd=base,
            env={
                "HOME": str(base),
                "CODEX_HOME": str(home),
                "PATH": os.environ["PATH"],
            },
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
            stderr=errors,
        )
        try:
            replied = await asyncio.wait_for(initialize(proc), timeout=20)
            proc.stdin.close()
            await asyncio.wait_for(proc.communicate(), timeout=20)
        finally:
            if proc.returncode is None:
                proc.kill()
                await proc.wait()
        errors.seek(0)
        detail = errors.read().decode(errors="replace").replace(str(base), "<fixture>")
    unchanged = path.read_text() == value and path.stat().st_mode & 0o777 == mode
    print(
        f"{base.name}  initialize={replied}  exit={proc.returncode}  unchanged={unchanged}"
    )
    if detail:
        print(detail.rstrip())
    return replied and proc.returncode == 0 and unchanged


async def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--seatbelt", action="store_true", help="deny writes to the ID only (macOS)"
    )
    parser.add_argument(
        "command", nargs="+", help="binary path and optional app-server subcommand"
    )
    args = parser.parse_args()
    if args.seatbelt and not Path("/usr/bin/sandbox-exec").is_file():
        parser.error("--seatbelt requires sandbox-exec on macOS")
    binary = shutil.which(args.command[0])
    if not binary:
        parser.error(f"Cannot find executable {args.command[0]}")
    args.command[0] = os.path.abspath(binary)
    with tempfile.TemporaryDirectory(prefix="codex-id-") as directory:
        root = Path(directory).resolve()
        if not await probe(args.command, root / "control", False, args.seatbelt):
            raise SystemExit("Writable control failed")
        if not await probe(args.command, root / "restricted", True, args.seatbelt):
            raise SystemExit(1)


if __name__ == "__main__":
    asyncio.run(main())
