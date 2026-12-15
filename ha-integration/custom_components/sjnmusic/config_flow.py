import voluptuous as vol
from homeassistant import config_entries
from homeassistant.core import callback
from homeassistant.data_entry_flow import FlowResult

from .const import CONF_HOST, CONF_PORT, CONF_TOKEN, DEFAULT_HOST, DEFAULT_PORT, DOMAIN


class SJNMusicConfigFlow(config_entries.ConfigFlow, domain=DOMAIN):
    VERSION = 1

    async def async_step_user(self, user_input: dict | None = None) -> FlowResult:
        errors: dict = {}
        if user_input is not None:
            return self.async_create_entry(
                title=f"SJNmusic ({user_input[CONF_HOST]})",
                data=user_input,
            )

        return self.async_show_form(
            step_id="user",
            data_schema=vol.Schema(
                {
                    vol.Required(CONF_HOST, default=DEFAULT_HOST): str,
                    vol.Required(CONF_PORT, default=DEFAULT_PORT): int,
                    vol.Optional(CONF_TOKEN): str,
                }
            ),
            errors=errors,
        )

    @staticmethod
    @callback
    def async_get_options_flow(config_entry: config_entries.ConfigEntry):
        return SJNMusicOptionsFlow(config_entry)


class SJNMusicOptionsFlow(config_entries.OptionsFlow):
    def __init__(self, config_entry: config_entries.ConfigEntry) -> None:
        self._config_entry = config_entry

    async def async_step_init(self, user_input: dict | None = None) -> FlowResult:
        if user_input is not None:
            return self.async_create_entry(title="", data=user_input)

        return self.async_show_form(
            step_id="init",
            data_schema=vol.Schema(
                {
                    vol.Optional(
                        CONF_HOST,
                        default=self._config_entry.options.get(CONF_HOST, self._config_entry.data.get(CONF_HOST)),
                    ): str,
                    vol.Optional(
                        CONF_PORT,
                        default=self._config_entry.options.get(CONF_PORT, self._config_entry.data.get(CONF_PORT, DEFAULT_PORT)),
                    ): int,
                    vol.Optional(
                        CONF_TOKEN,
                        default=self._config_entry.options.get(CONF_TOKEN, self._config_entry.data.get(CONF_TOKEN)),
                    ): str,
                }
            ),
        )
