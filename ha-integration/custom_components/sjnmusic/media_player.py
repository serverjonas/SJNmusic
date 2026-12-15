import logging
from datetime import timedelta
from typing import Any

from homeassistant.components.media_player import (
    MediaPlayerEntity,
    MediaPlayerEntityFeature,
    MediaType,
)
from homeassistant.config_entries import ConfigEntry
from homeassistant.core import HomeAssistant
from homeassistant.helpers.entity_platform import AddEntitiesCallback
from homeassistant.helpers.update_coordinator import (
    CoordinatorEntity,
    DataUpdateCoordinator,
)
from homeassistant.util import dt as dt_util

from .api import SJNMusicAPI
from .const import DOMAIN

_LOGGER = logging.getLogger(__name__)

SUPPORT_FEATURES = (
    MediaPlayerEntityFeature.PLAY
    | MediaPlayerEntityFeature.PAUSE
    | MediaPlayerEntityFeature.STOP
    | MediaPlayerEntityFeature.NEXT_TRACK
    | MediaPlayerEntityFeature.PREVIOUS_TRACK
    | MediaPlayerEntityFeature.VOLUME_SET
)


async def async_setup_entry(
    hass: HomeAssistant,
    entry: ConfigEntry,
    async_add_entities: AddEntitiesCallback,
) -> None:
    api: SJNMusicAPI = hass.data[DOMAIN][entry.entry_id]

    async def async_update_data() -> dict:
        data: dict = {}
        try:
            now = await api.now_playing()
            if isinstance(now, dict):
                data.update(now)
        except Exception as err:
            _LOGGER.warning("Failed to update SJNmusic now-playing: %s", err)

        try:
            vol = await api.volume()
            if isinstance(vol, dict):
                data["volume"] = vol.get("volume")
                data["volume_muted"] = vol.get("muted", False)
        except Exception as err:
            _LOGGER.warning("Failed to update SJNmusic volume: %s", err)

        return data

    coordinator = DataUpdateCoordinator(
        hass,
        _LOGGER,
        name=DOMAIN,
        update_method=async_update_data,
        update_interval=timedelta(seconds=5),
    )

    await coordinator.async_config_entry_first_refresh()

    async_add_entities([SJNMusicMediaPlayer(coordinator, api, entry)])


class SJNMusicMediaPlayer(CoordinatorEntity, MediaPlayerEntity):
    _attr_has_entity_name = True
    _attr_name = "SJNmusic"
    _attr_media_content_type = MediaType.MUSIC

    def __init__(
        self,
        coordinator: DataUpdateCoordinator,
        api: SJNMusicAPI,
        entry: ConfigEntry,
    ) -> None:
        super().__init__(coordinator)
        self._api = api
        self._entry = entry
        self._attr_unique_id = f"{entry.entry_id}-media_player"
        self._attr_device_info = {
            "identifiers": {(DOMAIN, entry.entry_id)},
            "name": "SJNmusic",
            "manufacturer": "SJNmusic",
            "model": "sjnmusicd",
        }

    @property
    def supported_features(self) -> int:
        return SUPPORT_FEATURES

    @property
    def state(self) -> str | None:
        data = self.coordinator.data or {}
        if not data:
            return None
        paused = data.get("paused", True)
        playing = data.get("playing", False)
        if paused or not playing:
            return "paused"
        return "playing"

    @property
    def media_title(self) -> str | None:
        data = self.coordinator.data or {}
        current = data.get("current") or {}
        return current.get("name")

    @property
    def media_artist(self) -> str | None:
        data = self.coordinator.data or {}
        current = data.get("current") or {}
        return current.get("artist")

    @property
    def media_album_name(self) -> str | None:
        data = self.coordinator.data or {}
        current = data.get("current") or {}
        return current.get("album")

    @property
    def media_duration(self) -> int | None:
        data = self.coordinator.data or {}
        duration = data.get("duration_secs")
        current = data.get("current") or {}
        if duration is None:
            duration = current.get("duration_secs")
        try:
            return int(duration) if duration is not None else None
        except (TypeError, ValueError):
            return None

    @property
    def media_position(self) -> int | None:
        data = self.coordinator.data or {}
        elapsed = data.get("elapsed_secs")
        try:
            return int(elapsed) if elapsed is not None else None
        except (TypeError, ValueError):
            return None

    @property
    def media_position_updated_at(self) -> Any | None:
        return dt_util.utcnow()

    @property
    def media_content_id(self) -> str | None:
        data = self.coordinator.data or {}
        current = data.get("current") or {}
        cid = current.get("id")
        return str(cid) if cid is not None else None

    @property
    def volume_level(self) -> float | None:
        data = self.coordinator.data or {}
        vol = data.get("volume")
        try:
            return float(vol) if vol is not None else None
        except (TypeError, ValueError):
            return None

    async def async_set_volume_level(self, volume: float) -> None:
        await self._api.set_volume(volume)
        await self.coordinator.async_request_refresh()

    async def async_media_play(self) -> None:
        await self._api.resume()
        await self.coordinator.async_request_refresh()

    async def async_media_pause(self) -> None:
        await self._api.pause()
        await self.coordinator.async_request_refresh()

    async def async_media_stop(self) -> None:
        await self._api.stop()
        await self.coordinator.async_request_refresh()

    async def async_media_next_track(self) -> None:
        await self._api.skip()
        await self.coordinator.async_request_refresh()

    async def async_media_previous_track(self) -> None:
        await self._api.previous()
        await self.coordinator.async_request_refresh()
