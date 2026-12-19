"""Assert invalid startup configuration fails cleanly without exposing secrets."""
import os
import subprocess
import sys
import tempfile

with tempfile.TemporaryDirectory() as directory:
    base = dict(os.environ, VOICE_SECRET_DIR=directory, VOICE_BRIDGE_KEY="", VOICE_CPA_KEY="")
    bridge = "fixture-bridge-" + "x" * 40
    for values, expected in (
        ({}, "bridge_key or VOICE_BRIDGE_KEY"),
        ({"VOICE_BRIDGE_KEY": bridge}, "cpa_key or VOICE_CPA_KEY"),
        ({"VOICE_BRIDGE_KEY": bridge, "VOICE_CPA_KEY": bridge}, "must differ"),
    ):
        result = subprocess.run(sys.argv[1:], env=base | values, capture_output=True, text=True, timeout=15)
        assert result.returncode == 2, (result.returncode, result.stderr)
        assert expected in result.stderr, result.stderr
        assert "Unhandled exception" not in result.stderr and bridge not in result.stderr
print("3 invalid startup configurations exited cleanly with actionable errors")
