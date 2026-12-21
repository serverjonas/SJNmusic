import aiohttp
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
            ct = resp.headers.get("Content-Type", "")
            if ct.startswith("application/json"):
                return await resp.json()
            return await resp.text()

    # ---------- status ----------
    async def now_playing(self) -> dict:
        return await self._request("GET", "/now-playing")

    async def volume(self) -> dict:
        return await self._request("GET", "/volume")

    async def queue(self) -> dict:
        return await self._request("GET", "/queue")

    async def smart_status(self) -> dict:
        return await self._request("GET", "/smart")

    async def repeat(self) -> dict:
        return await self._request("GET", "/repeat")

    async def playlists(self) -> dict:
        return await self._request("GET", "/playlists")

    async def stats(self) -> dict:
        return await self._request("GET", "/stats")

    async def history(self, limit: int = 10) -> dict:
        return await self._request("GET", f"/history?limit={limit}")

    async def downloads(self) -> dict:
        return await self._request("GET", "/downloads")

    # ---------- playback ----------
    async def play(self, query: str) -> dict:
        return await self._request("POST", "/play", json={"query": query})

    async def add(self, query: str) -> dict:
        return await self._request("POST", "/add", json={"query": query})

    async def pause(self) -> dict:
        return await self._request("POST", "/pause")

    async def resume(self) -> dict:
        return await self._request("POST", "/resume")

    async def skip(self) -> dict:
        return await self._request("POST", "/skip")

    async def seek(self, secs: float) -> dict:
        return await self._request("POST", "/seek", json={"secs": secs})

    async def play_all(self) -> dict:
        return await self._request("POST", "/play/all")

    async def set_volume(self, volume: float) -> dict:
        return await self._request("POST", "/volume", json={"volume": volume})

    async def set_repeat(self, mode: str) -> dict:
        return await self._request("POST", "/repeat", json={"mode": mode})

    # ---------- queue ----------
    async def queue_clear(self) -> dict:
        return await self._request("POST", "/queue/clear")

    async def queue_shuffle(self) -> dict:
        return await self._request("POST", "/queue/shuffle")

    async def queue_remove(self, pos: int) -> dict:
        return await self._request("POST", "/queue/remove", json={"pos": pos})

    async def queue_jump(self, pos: int) -> dict:
        return await self._request("POST", "/queue/jump", json={"pos": pos})

    # ---------- smart ----------
    async def smart_start(self) -> dict:
        return await self._request("POST", "/smart")

    async def smart_stop(self) -> dict:
        return await self._request("POST", "/smart/stop")

    # ---------- playlists ----------
    async def playlist_create(self, name: str) -> dict:
        return await self._request("POST", "/playlists", json={"name": name})

    async def playlist_play(self, name: str) -> dict:
        return await self._request("POST", f"/playlists/{name}/play")

    async def playlist_add(self, name: str, query: str) -> dict:
        return await self._request("POST", f"/playlists/{name}/add", json={"query": query})

    async def playlist_delete(self, name: str) -> dict:
        return await self._request("DELETE", f"/playlists/{name}")

    async def playlist_duplicate(self, name: str, new_name: str) -> dict:
        return await self._request("POST", f"/playlists/{name}/duplicate", json={"name": new_name})

    # ---------- library ----------
    async def songs(self, q: Optional[str] = None) -> dict:
        path = "/songs" if not q else f"/songs?q={q}"
        return await self._request("GET", path)

    async def search(self, q: str) -> dict:
        return await self._request("GET", f"/search?q={q}")

    async def import_files(self, paths: list[str]) -> dict:
        return await self._request("POST", "/import", json={"paths": paths})

    async def init(self, song: str, url: Optional[str] = None) -> dict:
        body: dict = {"song": song}
        if url:
            body["url"] = url
        return await self._request("POST", "/init", json=body)
