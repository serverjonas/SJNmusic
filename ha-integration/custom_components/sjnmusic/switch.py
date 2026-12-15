import logging

from homeassistant.components.switch import SwitchEntity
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
    async_add_entities([SJNMusicSmartSwitch(api, entry)])


class SJNMusicSmartSwitch(SwitchEntity):
    _attr_has_entity_name = True
    _attr_name = "Smart Mode"
    _attr_icon = "mdi:brain"

    def __init__(self, api: SJNMusicAPI, entry: ConfigEntry) -> None:
        self._api = api
        self._entry = entry
        self._attr_unique_id = f"{entry.entry_id}-switch-smart"
        self._attr_is_on = False
        self._attr_device_info = {
            "identifiers": {(DOMAIN, entry.entry_id)},
            "name": "SJNmusic",
            "manufacturer": "SJNmusic",
            "model": "sjnmusicd",
        }

    async def async_added_to_hass(self) -> None:
        await super().async_added_to_hass()
        await self._async_update_status()

    async def _async_update_status(self) -> None:
        try:
            sm = await self._api.smart_status()
            self._attr_is_on = bool(sm and sm.get("active"))
        except Exception as err:
            _LOGGER.warning("Failed to load smart status: %s", err)

    async def async_turn_on(self, **kwargs) -> None:
        try:
            await self._api.smart_start()
            self._attr_is_on = True
            self.async_write_ha_state()
        except Exception as err:
            _LOGGER.error("Smart start failed: %s", err)

    async def async_turn_off(self, **kwargs) -> None:
        try:
            await self._api.smart_stop()
            self._attr_is_on = False
            self.async_write_ha_state()
        except Exception as err:
            _LOGGER.error("Smart stop failed: %s", err)
