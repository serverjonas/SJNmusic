import aiohttp
import asyncio
from typing import Any, Optional


class SJNMusicAPI:
    def __init__(self, session: aiohttp.ClientSession, host: str, port: int, token: Optional[str] = None) -> None:
        self._session = session
        self._host = host
        self._port = port
        self._token = token

    @property
    def base_url(self) -> str:
        return f"http://{self._host}:{self._port}"

    def _headers(self) -> dict:
        headers: dict = {}
        if self._token:
            headers["Authorization"] = f"Bearer {self._token}"
        return headers

    async def _request(self, method: str, path: str, json: Optional[dict] = None) -> Any:
        url = f"{self.base_url}{path}"
        async with self._session.request(method, url, headers=self._headers(), json=json, timeout=10) as resp:
            if resp.status >= 400:
                text = await resp.text()
                raise aiohttp.ClientResponseError(
                    resp.request_info,
                    resp.history,
                    status=resp.status,
                    message=text,
                    headers=resp.headers,
                )
            if resp.content_type == "application/json" or resp.headers.get("Content-Type", "").startswith("application/json"):
                return await resp.json()
            return await resp.text()

    async def now_playing(self) -> dict:
        return await self._request("GET", "/now-playing")

    async def volume(self) -> dict:
        return await self._request("GET", "/volume")

    async def play(self, query: str) -> dict:
        return await self._request("POST", "/play", json={"query": query})

    async def pause(self) -> dict:
        return await self._request("POST", "/pause")

    async def resume(self) -> dict:
        return await self._request("POST", "/resume")

    async def stop(self) -> dict:
        return await self._request("POST", "/stop")

    async def skip(self) -> dict:
        return await self._request("POST", "/skip")

    async def previous(self) -> dict:
        return await self._request("POST", "/previous")

    async def set_volume(self, volume: float) -> dict:
        return await self._request("POST", "/volume", json={"volume": volume})
