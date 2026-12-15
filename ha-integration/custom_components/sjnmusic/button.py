import logging
from typing import Any

from homeassistant.components.button import ButtonEntity
from homeassistant.config_entries import ConfigEntry
from homeassistant.core import HomeAssistant
from homeassistant.helpers.entity_platform import AddEntitiesCallback

from .api import SJNMusicAPI
from .const import DOMAIN

_LOGGER = logging.getLogger(__name__)


async def async_setup_entry(
    hass: HomeAssistant,
    entry: ConfigEntry,
    async_add_entities: AddEntitiesCallback,
) -> None:
    api: SJNMusicAPI = hass.data[DOMAIN][entry.entry_id]

    async_add_entities(
        [
            SJNMusicPlayPauseButton(api, entry),
            SJNMusicSkipButton(api, entry),
            SJNMusicStopButton(api, entry),
            SJNMusicPlayAllButton(api, entry),
            SJNMusicSmartStartButton(api, entry),
            SJNMusicSmartStopButton(api, entry),
            SJNMusicQueueClearButton(api, entry),
            SJNMusicQueueShuffleButton(api, entry),
        ]
    )


class _BaseButton(ButtonEntity):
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
        self._attr_unique_id = f"{entry.entry_id}-button-{key}"

    async def async_press(self) -> None:
        raise NotImplementedError


class SJNMusicPlayPauseButton(_BaseButton):
    def __init__(self, api: SJNMusicAPI, entry: ConfigEntry) -> None:
        super().__init__(api, entry, "play_pause", "Play / Pause", "mdi:play-pause")

    async def async_press(self) -> None:
        try:
            now = await self._api.now_playing()
            paused = now.get("paused", True)
            playing = now.get("playing", False)
            if paused or not playing:
                await self._api.resume()
            else:
                await self._api.pause()
        except Exception as err:
            _LOGGER.error("Play/pause failed: %s", err)


class SJNMusicSkipButton(_BaseButton):
    def __init__(self, api: SJNMusicAPI, entry: ConfigEntry) -> None:
        super().__init__(api, entry, "skip", "Skip", "mdi:skip-next")

    async def async_press(self) -> None:
        try:
            await self._api.skip()
        except Exception as err:
            _LOGGER.error("Skip failed: %s", err)


class SJNMusicStopButton(_BaseButton):
    def __init__(self, api: SJNMusicAPI, entry: ConfigEntry) -> None:
        super().__init__(api, entry, "stop", "Stop", "mdi:stop")

    async def async_press(self) -> None:
        try:
            await self._api.pause()
        except Exception as err:
            _LOGGER.error("Stop failed: %s", err)


class SJNMusicPlayAllButton(_BaseButton):
    def __init__(self, api: SJNMusicAPI, entry: ConfigEntry) -> None:
        super().__init__(api, entry, "play_all", "Play All", "mdi:playlist-play")

    async def async_press(self) -> None:
        try:
            await self._api.play_all()
        except Exception as err:
            _LOGGER.error("Play all failed: %s", err)


class SJNMusicSmartStartButton(_BaseButton):
    def __init__(self, api: SJNMusicAPI, entry: ConfigEntry) -> None:
        super().__init__(api, entry, "smart_start", "Smart Start", "mdi:brain")

    async def async_press(self) -> None:
        try:
            await self._api.smart_start()
        except Exception as err:
            _LOGGER.error("Smart start failed: %s", err)


class SJNMusicSmartStopButton(_BaseButton):
    def __init__(self, api: SJNMusicAPI, entry: ConfigEntry) -> None:
        super().__init__(api, entry, "smart_stop", "Smart Stop", "mdi:brain-off")

    async def async_press(self) -> None:
        try:
            await self._api.smart_stop()
        except Exception as err:
            _LOGGER.error("Smart stop failed: %s", err)


class SJNMusicQueueClearButton(_BaseButton):
    def __init__(self, api: SJNMusicAPI, entry: ConfigEntry) -> None:
        super().__init__(api, entry, "queue_clear", "Clear Queue", "mdi:delete")

    async def async_press(self) -> None:
        try:
            await self._api.queue_clear()
        except Exception as err:
            _LOGGER.error("Queue clear failed: %s", err)


class SJNMusicQueueShuffleButton(_BaseButton):
    def __init__(self, api: SJNMusicAPI, entry: ConfigEntry) -> None:
        super().__init__(api, entry, "queue_shuffle", "Shuffle Queue", "mdi:shuffle")

    async def async_press(self) -> None:
        try:
            await self._api.queue_shuffle()
        except Exception as err:
            _LOGGER.error("Queue shuffle failed: %s", err)
