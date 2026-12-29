"""Offline protobuf smoke test with the pinned client installed."""

import asyncio
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import androidtvremote2 as lib
from androidtv_remote_plugin import Plugin
from androidtvremote2.remotemessage_pb2 import RemoteKeyCode, RemoteMessage


class Protocol(unittest.IsolatedAsyncioTestCase):
    async def test_fragmented_messages_and_key(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.addCleanup(os.umask, os.umask(0o077))
            out = []
            p = Plugin(lib, Path(tmp), lambda **kw: out.append(kw["params"]))
            api = p.api("127.0.0.1", True)
            assert await api.async_generate_cert_if_missing()
            assert (
                Path(tmp) / "androidtv_remote_key.pem"
            ).stat().st_mode & 0o777 == 0o600
            assert not await api.async_generate_cert_if_missing()
            transport = Mock()
            transport.is_closing.return_value = False

            def push(proto, msg):
                data = msg.SerializeToString()
                assert len(data) < 128
                proto.data_received(bytes([len(data)]) + data[:1])
                proto.data_received(data[1:])

            async def connect(factory, *args, **kwargs):
                assert kwargs["ssl"]
                protocol = factory()
                protocol.connection_made(transport)
                push(protocol, RemoteMessage(remote_start={"started": True}))
                return transport, protocol

            with patch.object(asyncio.get_running_loop(), "create_connection", connect):
                await p.handle(
                    "entry.setup",
                    {
                        "entry_id": "tv",
                        "data": {
                            "host": "127.0.0.1",
                            "name": "Den",
                            "mac": "02:00:00:00:ab:cd",
                        },
                        "options": {},
                    },
                )
                proto = p.entries["tv"].api._remote_message_protocol
                push(
                    proto,
                    RemoteMessage(
                        remote_set_volume_level={"volume_level": 3, "volume_max": 10}
                    ),
                )
                assert out[-1]["attributes"]["volume_level"] == 0.3
                push(
                    proto,
                    RemoteMessage(
                        remote_ime_key_inject={
                            "app_info": {"app_package": "org.example"}
                        }
                    ),
                )
                assert out[-2]["attributes"]["current_activity"] == "org.example"
                await p.handle(
                    "entity.call",
                    {
                        "domain": "remote",
                        "entry_id": "tv",
                        "unique_id": "remote:02:00:00:00:ab:cd",
                        "service": "send_command",
                        "data": {"command": ["DPAD_UP"], "delay_secs": 0},
                    },
                )
                assert (
                    RemoteMessage.FromString(
                        transport.write.call_args.args[0]
                    ).remote_key_inject.key_code
                    == RemoteKeyCode.KEYCODE_DPAD_UP
                )
                p.close()
                transport.close.assert_called()
