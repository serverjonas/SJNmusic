import logging
from typing import Any

from homeassistant.components.select import SelectEntity
from homeassistant.config_entries import ConfigEntry
from homeassistant.core import HomeAssistant
from homeassistant.helpers.entity_platform import AddEntitiesCallback

from .api import SJNMusicAPI
from .const import DOMAIN

_LOGGER = logging.getLogger(__name__)

REPEAT_MODES = ["off", "one", "all"]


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
