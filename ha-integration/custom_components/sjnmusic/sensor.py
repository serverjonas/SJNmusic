import logging
from typing import Any

from homeassistant.components.sensor import (
    SensorEntity,
    SensorStateClass,
    SensorDeviceClass,
)
from homeassistant.config_entries import ConfigEntry
from homeassistant.core import HomeAssistant
from homeassistant.helpers.entity import EntityCategory
from homeassistant.helpers.entity_platform import AddEntitiesCallback
from homeassistant.helpers.update_coordinator import (
    CoordinatorEntity,
    DataUpdateCoordinator,
)
from homeassistant.util import dt as dt_util

from .api import SJNMusicAPI
from .const import DOMAIN

_LOGGER = logging.getLogger(__name__)


def _song_label(song: dict | None) -> str | None:
    if not isinstance(song, dict):
        return None
    name = str(song.get("name") or "").strip()
    if not name:
        return None
    artist = str(song.get("artist") or "").strip()
    return f"{artist} – {name}" if artist else name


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
            _LOGGER.warning("Failed to update now-playing: %s", err)

        try:
            vol = await api.volume()
            if isinstance(vol, dict):
                data["volume"] = vol.get("volume")
        except Exception as err:
            _LOGGER.warning("Failed to update volume: %s", err)

        try:
            q = await api.queue()
            if isinstance(q, dict):
                data["queue"] = q.get("queue", [])
                data["queue_len"] = len(q.get("queue", []))
                data["current"] = q.get("current")
                data["repeat"] = q.get("repeat")
                data["mode"] = q.get("mode")
        except Exception as err:
            _LOGGER.warning("Failed to update queue: %s", err)

        try:
            sm = await api.smart_status()
            if isinstance(sm, dict):
                data["smart"] = sm
        except Exception as err:
            _LOGGER.warning("Failed to update smart: %s", err)

        try:
            st = await api.stats()
            if isinstance(st, dict):
                data["stats"] = st
        except Exception as err:
            _LOGGER.warning("Failed to update stats: %s", err)

        return data

    coordinator = DataUpdateCoordinator(
        hass,
        _LOGGER,
        name=DOMAIN,
        update_method=async_update_data,
        update_interval=__import__("datetime").timedelta(seconds=5),
    )

    await coordinator.async_config_entry_first_refresh()

    async_add_entities(
        [
            SJNMusicNowPlayingSensor(coordinator, api, entry),
            SJNMusicPlayingQueueSensor(coordinator, api, entry),
            SJNMusicSmartSensor(coordinator, api, entry),
            SJNMusicQueueLengthSensor(coordinator, api, entry),
            SJNMusicRepeatSensor(coordinator, api, entry),
            SJNMusicVolumeSensor(coordinator, api, entry),
        ]
    )


class _BaseSensor(CoordinatorEntity, SensorEntity):
    _attr_has_entity_name = True
    _attr_entity_category = EntityCategory.DIAGNOSTIC

    def __init__(
        self,
        coordinator: DataUpdateCoordinator,
        api: SJNMusicAPI,
        entry: ConfigEntry,
        sensor_key: str,
        name: str,
        icon: str,
    ) -> None:
        super().__init__(coordinator)
        self._api = api
        self._entry = entry
        self._sensor_key = sensor_key
        self._attr_name = name
        self._attr_icon = icon
        self._attr_unique_id = f"{entry.entry_id}-{sensor_key}"
        self._attr_device_info = {
            "identifiers": {(DOMAIN, entry.entry_id)},
            "name": "SJNmusic",
            "manufacturer": "SJNmusic",
            "model": "sjnmusicd",
        }

    @property
    def data(self) -> dict:
        return self.coordinator.data or {}


class SJNMusicNowPlayingSensor(_BaseSensor):
    _attr_device_class = SensorDeviceClass.ENUM
    _attr_options = ["playing", "paused", "idle", "off"]

    def __init__(self, coordinator, api, entry):
        super().__init__(coordinator, api, entry, "now_playing", "Now Playing", "mdi:play-circle")

    @property
    def native_value(self) -> str | None:
        data = self.data
        if not data:
            return None
        paused = data.get("paused", True)
        playing = data.get("playing", False)
        if paused or not playing:
            return "paused"
        return "playing"

    @property
    def extra_state_attributes(self) -> dict:
        data = self.data
        current = data.get("current") or {}
        return {
            "title": current.get("name"),
            "artist": current.get("artist"),
            "album": current.get("album"),
            "duration_secs": data.get("duration_secs") or current.get("duration_secs"),
            "elapsed_secs": data.get("elapsed_secs"),
            "media_content_id": current.get("id"),
            "updated_at": dt_util.utcnow().isoformat(),
        }


class SJNMusicPlayingQueueSensor(_BaseSensor):
    """Shows the song that is currently playing and the upcoming queue."""

    _attr_entity_category = None

    def __init__(self, coordinator, api, entry):
        super().__init__(
            coordinator, api, entry, "playing", "Playing", "mdi:music-note"
        )

    @property
    def native_value(self) -> str | None:
        data = self.data
        if not data:
            return None
        playing = data.get("playing", False)
        paused = data.get("paused", True)
        if not playing:
            return "Idle"
        if paused:
            return "Paused"
        label = _song_label(data.get("current"))
        return label[:255] if label else "Playing"

    @property
    def extra_state_attributes(self) -> dict:
        data = self.data
        playing = bool(data.get("playing", False))
        paused = bool(data.get("paused", True))
        status = "idle" if not playing else ("paused" if paused else "playing")
        queue = data.get("queue") or []
        labels = []
        for song in queue:
            label = _song_label(song)
            if label:
                labels.append(label)
        return {
            "status": status,
            "now_playing": _song_label(data.get("current")) if playing else None,
            "queue": labels,
            "queue_length": len(labels),
        }


class SJNMusicSmartSensor(_BaseSensor):
    def __init__(self, coordinator, api, entry):
        super().__init__(coordinator, api, entry, "smart", "Smart Mode", "mdi:brain")

    @property
    def native_value(self) -> str | None:
        smart = self.data.get("smart")
        if not smart:
            return None
        return "active" if smart.get("active") else "inactive"

    @property
    def extra_state_attributes(self) -> dict:
        smart = self.data.get("smart") or {}
        return {
            "active": smart.get("active", False),
            "queue_size": smart.get("queue_size"),
            "current_track": smart.get("current_track"),
            "upcoming": smart.get("upcoming"),
        }


class SJNMusicQueueLengthSensor(_BaseSensor):
    _attr_state_class = SensorStateClass.MEASUREMENT
    _attr_native_unit_of_measurement = "tracks"

    def __init__(self, coordinator, api, entry):
        super().__init__(coordinator, api, entry, "queue_length", "Queue Length", "mdi:format-list-numbered")

    @property
    def native_value(self) -> int | None:
        return self.data.get("queue_len")


class SJNMusicRepeatSensor(_BaseSensor):
    def __init__(self, coordinator, api, entry):
        super().__init__(coordinator, api, entry, "repeat_mode", "Repeat Mode", "mdi:repeat")

    @property
    def native_value(self) -> str | None:
        data = self.data
        return data.get("repeat") or data.get("mode")


class SJNMusicVolumeSensor(_BaseSensor):
    _attr_state_class = SensorStateClass.MEASUREMENT
    _attr_native_unit_of_measurement = "%"
    _attr_device_class = SensorDeviceClass.VOLUME

    def __init__(self, coordinator, api, entry):
        super().__init__(coordinator, api, entry, "volume_level", "Volume Level", "mdi:volume-high")

    @property
    def native_value(self) -> float | None:
        vol = self.data.get("volume")
        try:
            return float(vol) * 100 if vol is not None else None
        except (TypeError, ValueError):
            return None
