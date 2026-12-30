"""Home Connect authentication using HA's local OAuth refresh parameters."""

import asyncio
import hashlib
import json
import os
import tempfile
import time
from contextvars import ContextVar
from pathlib import Path

from aiohomeconnect.client import AbstractAuth
from aiohomeconnect.const import API_ENDPOINT, OAUTH2_TOKEN
from aiohomeconnect.model.error import UnauthorizedError

# Track the credential actually used to build this task's SDK headers.
# The marker avoids keeping credentials in the task context.
_request_generation = ContextVar("home_connect_request_generation", default=None)


def save_token(path, token):
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as f:
        try:
            f.write(json.dumps(token).encode())
            f.flush()
            os.fsync(f.fileno())
            os.replace(f.name, path)
        finally:
            Path(f.name).unlink(missing_ok=True)


class OAuth(AbstractAuth):
    def __init__(self, http, directory, entry, data):
        super().__init__(http, API_ENDPOINT)
        self.rotation_lock = asyncio.Lock()
        self.generation = object()
        self.directory = directory
        self.implementation = data.get("auth_implementation", "home_connect")
        self.token = dict(data.get("token") or {})
        if not self.token.get("access_token"):
            raise PermissionError
        # A reimport with replacement credentials must supersede the cache.
        seed = json.dumps(
            [
                entry,
                self.implementation,
                self.token.get("refresh_token"),
                self.token["access_token"],
            ]
        )
        self.path = directory / (hashlib.sha256(seed.encode()).hexdigest() + ".json")
        if self.path.exists():
            self.token = json.loads(self.path.read_text())

    async def request(self, method, url, **kwargs):
        try:
            return await super().request(method, url, **kwargs)
        except UnauthorizedError:
            # Expire the token for the next request. Only the monitor can
            # retry a read. A button press must never be replayed.
            self.expire_rejected_token()
            raise

    def expire_rejected_token(self):
        if _request_generation.get() is self.generation:
            self.token["expires_at"] = 0

    async def async_get_access_token(self):
        # The event stream and button calls share a rotating refresh token.
        async with self.rotation_lock:
            token = await self._access_token()
            _request_generation.set(self.generation)
            return token

    async def _access_token(self):
        if self.token.get("expires_at", 0) <= time.time() + 20:
            rotation = asyncio.create_task(self.refresh())
            # Neither setup timeout nor unload may interrupt persistence.
            # asyncio.wait leaves the exchange alive on caller cancellation.
            cancelled = False
            while not rotation.done():
                try:
                    await asyncio.wait({rotation})
                except asyncio.CancelledError:
                    cancelled = True
            if cancelled:
                rotation.exception()
                raise asyncio.CancelledError
            rotation.result()
        return self.token["access_token"]

    async def refresh(self):
        try:
            apps = json.loads((self.directory / "oauth.json").read_text())
            app = apps[self.implementation]
            form = {
                "client_id": app["client_id"],
                "refresh_token": self.token["refresh_token"],
                "grant_type": "refresh_token",
            }
            if app.get("client_secret"):
                form["client_secret"] = app["client_secret"]
        except (KeyError, FileNotFoundError, ValueError) as exc:
            raise PermissionError from exc
        async with asyncio.timeout(10):
            response = await self.client.post(
                OAUTH2_TOKEN, data=form, follow_redirects=False
            )
        if response.status_code in (400, 401, 403):
            raise PermissionError
        response.raise_for_status()
        new = response.json()
        if not new.get("access_token"):
            raise PermissionError
        self.token.update(new, expires_at=time.time() + int(new["expires_in"]))
        self.generation = object()
        await asyncio.to_thread(save_token, self.path, self.token.copy())
