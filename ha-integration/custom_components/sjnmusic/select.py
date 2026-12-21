import logging
from datetime import timedelta
from typing import Any

from homeassistant.components.select import SelectEntity
from homeassistant.config_entries import ConfigEntry
from homeassistant.core import HomeAssistant
from homeassistant.helpers.entity_platform import AddEntitiesCallback

from .api import SJNMusicAPI
from .const import DOMAIN

_LOGGER = logging.getLogger(__name__)

REPEAT_MODES = ["off", "one", "all"]

# How often the song picker reloads the library and now-playing state.
SCAN_INTERVAL = timedelta(seconds=60)


async def async_setup_entry(
    hass: HomeAssistant,
    entry: ConfigEntry,
    async_add_entities: AddEntitiesCallback,
) -> None:
    api: SJNMusicAPI = hass.data[DOMAIN][entry.entry_id]

    async_add_entities(
        [
            SJNMusicRepeatSelect(api, entry),
            SJNMusicPlaylistSelect(api, entry),
            SJNMusicSongSelect(api, entry),
        ]
    )


class _BaseSelect(SelectEntity):
    _attr_has_entity_name = True
    _attr_device_info = {
        "identifiers": {(DOMAIN, "placeholder")},
        "name": "SJNmusic",
        "manufacturer": "SJNmusic",
        "model": "sjnmusicd",
    }

    def __init__(self, api: SJNMusicAPI, entry: ConfigEntry, key: str, name: str, icon: str) -> None:
        self._api = api
        self._entry = entry
        self._attr_name = name
        self._attr_icon = icon
        self._attr_unique_id = f"{entry.entry_id}-select-{key}"
        self._attr_current_option: str | None = None


class SJNMusicRepeatSelect(_BaseSelect):
    def __init__(self, api: SJNMusicAPI, entry: ConfigEntry) -> None:
        super().__init__(api, entry, "repeat", "Repeat Mode", "mdi:repeat")
        self._attr_options = REPEAT_MODES

    async def async_select_option(self, option: str) -> None:
        try:
            await self._api.set_repeat(option)
            self._attr_current_option = option
            self.async_write_ha_state()
        except Exception as err:
            _LOGGER.error("Set repeat failed: %s", err)

    @property
    def current_option(self) -> str | None:
        return self._attr_current_option

    async def async_added_to_hass(self) -> None:
        await super().async_added_to_hass()
        try:
            rep = await self._api.repeat()
            mode = rep.get("mode") if isinstance(rep, dict) else None
            if mode in REPEAT_MODES:
                self._attr_current_option = mode
                self.async_write_ha_state()
        except Exception as err:
            _LOGGER.warning("Failed to load repeat mode: %s", err)


class SJNMusicSongSelect(_BaseSelect):
    """Pick one song from the library and play it."""

    MAX_LABEL_LEN = 230

    def __init__(self, api: SJNMusicAPI, entry: ConfigEntry) -> None:
        super().__init__(api, entry, "song", "Song", "mdi:music-note")
        self._attr_options: list[str] = []
        self._songs: dict[str, dict[str, Any]] = {}

    @classmethod
    def _song_label(cls, song: dict[str, Any]) -> str:
        name = str(song.get("name") or "").strip() or "Untitled"
        artist = str(song.get("artist") or "").strip()
        label = f"{artist} – {name}" if artist else name
        return label[: cls.MAX_LABEL_LEN]

    def _apply_songs(self, songs: list[dict[str, Any]]) -> None:
        counts: dict[str, int] = {}
        entries: list[tuple[str, dict[str, Any]]] = []
        for song in songs:
            if not isinstance(song, dict):
                continue
            base = self._song_label(song)
            counts[base] = counts.get(base, 0) + 1
            entries.append((base, song))

        entries.sort(key=lambda item: (item[0].lower(), item[1].get("id") or 0))
        mapping: dict[str, dict[str, Any]] = {}
        for base, song in entries:
            label = base
            if counts[base] > 1:
                song_id = song.get("id")
                label = f"{base} ({song_id})" if song_id is not None else base
                while label in mapping:
                    label = f"{label} •"
            mapping[label] = song

        self._songs = mapping
        self._attr_options = list(mapping.keys())

    async def _async_refresh(self) -> None:
        try:
            data = await self._api.songs()
            songs = data.get("songs", []) if isinstance(data, dict) else []
            self._apply_songs(songs if isinstance(songs, list) else [])
        except Exception as err:
            _LOGGER.warning("Failed to load songs: %s", err)
            return

        # Mirror the song that is actually playing, so the dropdown shows it
        # even when playback started elsewhere (smart mode, service, GUI).
        try:
            now = await self._api.now_playing()
            current = now.get("current") if isinstance(now, dict) else None
            current_id = current.get("id") if isinstance(current, dict) else None
        except Exception as err:
            _LOGGER.warning("Failed to load now-playing: %s", err)
            if self._attr_current_option not in self._songs:
                self._attr_current_option = None
            return

        matched: str | None = None
        if current_id is not None:
            for label, song in self._songs.items():
                if song.get("id") == current_id:
                    matched = label
                    break
        self._attr_current_option = matched

    async def async_select_option(self, option: str) -> None:
        song = self._songs.get(option)
        if song is None:
            _LOGGER.warning("Unknown SJNmusic song: %s", option)
            return
        name = str(song.get("name") or "").strip()
        if not name:
            _LOGGER.warning("SJNmusic song has no name: %s", option)
            return
        try:
            await self._api.play(name)
            self._attr_current_option = option
            self.async_write_ha_state()
        except Exception as err:
            _LOGGER.error("Play song failed: %s", err)

    @property
    def current_option(self) -> str | None:
        return self._attr_current_option

    async def async_added_to_hass(self) -> None:
        await super().async_added_to_hass()
        await self._async_refresh()
        self.async_write_ha_state()

    async def async_update(self) -> None:
        await self._async_refresh()


class SJNMusicPlaylistSelect(_BaseSelect):
    def __init__(self, api: SJNMusicAPI, entry: ConfigEntry) -> None:
        super().__init__(api, entry, "playlist", "Playlist", "mdi:playlist")
        self._attr_options: list[str] = []

    async def async_select_option(self, option: str) -> None:
        try:
            await self._api.playlist_play(option)
            self._attr_current_option = option
            self.async_write_ha_state()
        except Exception as err:
            _LOGGER.error("Play playlist failed: %s", err)

    @property
    def current_option(self) -> str | None:
        return self._attr_current_option

    async def async_added_to_hass(self) -> None:
        await super().async_added_to_hass()
        try:
            pl = await self._api.playlists()
            if isinstance(pl, dict):
                names = list(pl.keys())
                self._attr_options = names
                if names:
                    self._attr_current_option = names[0]
                self.async_write_ha_state()
        except Exception as err:
            _LOGGER.warning("Failed to load playlists: %s", err)
