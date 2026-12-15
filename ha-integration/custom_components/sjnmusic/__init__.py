import logging
from typing import Any

from homeassistant.config_entries import ConfigEntry
from homeassistant.const import CONF_HOST, CONF_PORT, CONF_TOKEN
from homeassistant.core import HomeAssistant, ServiceCall
from homeassistant.helpers import config_validation as cv
from homeassistant.helpers.aiohttp_client import async_get_clientsession
import voluptuous as vol

from .api import SJNMusicAPI
from .const import (
    CONF_HOST,
    CONF_PORT,
    CONF_TOKEN,
    DOMAIN,
    PLATFORMS,
    SERVICE_ADD,
    SERVICE_IMPORT,
    SERVICE_INIT,
    SERVICE_PLAY,
    SERVICE_QUEUE_CLEAR,
    SERVICE_QUEUE_SHUFFLE,
    SERVICE_SMART_START,
    SERVICE_SMART_STOP,
)

_LOGGER = logging.getLogger(__name__)

SERVICE_SCHEMAS = {
    SERVICE_PLAY: vol.Schema({vol.Required("query"): cv.string}),
    SERVICE_INIT: vol.Schema({vol.Required("song"): cv.string, vol.Optional("url"): cv.string}),
    SERVICE_ADD: vol.Schema({vol.Required("query"): cv.string}),
    SERVICE_IMPORT: vol.Schema({vol.Required("paths"): cv.ensure_list}),
    SERVICE_QUEUE_CLEAR: vol.Schema({}),
    SERVICE_QUEUE_SHUFFLE: vol.Schema({}),
    SERVICE_SMART_START: vol.Schema({}),
    SERVICE_SMART_STOP: vol.Schema({}),
}


async def async_setup_entry(hass: HomeAssistant, entry: ConfigEntry) -> bool:
    host = entry.data[CONF_HOST]
    port = entry.data.get(CONF_PORT, 8080)
    token = entry.data.get(CONF_TOKEN)

    session = async_get_clientsession(hass)
    api = SJNMusicAPI(session, host, port, token)

    hass.data.setdefault(DOMAIN, {})[entry.entry_id] = api

    await hass.config_entries.async_forward_entry_setups(entry, PLATFORMS)

    # Register domain-wide services (only once)
    if not hass.data[DOMAIN].get("_services_registered"):
        hass.data[DOMAIN]["_services_registered"] = True

        async def handle_service(call: ServiceCall) -> None:
            api: SJNMusicAPI = hass.data[DOMAIN][entry.entry_id]
            service = call.service
            data = call.data

            try:
                if service == SERVICE_PLAY:
                    await api.play(data["query"])
                elif service == SERVICE_INIT:
                    await api.init(data["song"], data.get("url"))
                elif service == SERVICE_ADD:
                    await api.add(data["query"])
                elif service == SERVICE_IMPORT:
                    await api.import_files(data["paths"])
                elif service == SERVICE_QUEUE_CLEAR:
                    await api.queue_clear()
                elif service == SERVICE_QUEUE_SHUFFLE:
                    await api.queue_shuffle()
                elif service == SERVICE_SMART_START:
                    await api.smart_start()
                elif service == SERVICE_SMART_STOP:
                    await api.smart_stop()
            except Exception as err:
                _LOGGER.error("Service %s failed: %s", service, err)

        for service, schema in SERVICE_SCHEMAS.items():
            hass.services.async_register(DOMAIN, service, handle_service, schema=schema)

    return True


async def async_unload_entry(hass: HomeAssistant, entry: ConfigEntry) -> bool:
    unload_ok = await hass.config_entries.async_unload_platforms(entry, PLATFORMS)
    if unload_ok:
        hass.data[DOMAIN].pop(entry.entry_id, None)
        # Clean up services when last entry unloads
        if not hass.data[DOMAIN]:
            for service in SERVICE_SCHEMAS:
                hass.services.async_remove(DOMAIN, service)
            hass.data[DOMAIN]["_services_registered"] = False
    return unload_ok
