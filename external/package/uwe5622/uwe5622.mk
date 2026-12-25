################################################################################
#
# uwe5622: Wi-Fi driver and firmware of the Orange Pi Zero 3
#
################################################################################

UWE5622_VERSION = 3e78160447f1a3bd000d8381200ba6442f845b90
UWE5622_SITE = $(call github,armbian,drivers,$(UWE5622_VERSION))
UWE5622_LICENSE = GPL-2.0 (driver), proprietary (firmware)

UWE5622_FIRMWARE_VERSION = 0fd4fb898218bca0624868aedefa4c1ed87570d3
UWE5622_FIRMWARE_FILES = wcnmodem.bin wifi_2355b001_1ant.ini
UWE5622_EXTRA_DOWNLOADS = $(addprefix https://raw.githubusercontent.com/armbian/firmware/$(UWE5622_FIRMWARE_VERSION)/uwe5622/,$(UWE5622_FIRMWARE_FILES))

UWE5622_MODULE_SUBDIRS = uwe5622
UWE5622_MODULE_MAKE_OPTS = \
	CONFIG_AW_WIFI_DEVICE_UWE5622=y \
	CONFIG_WLAN_UWE5622=m

# The driver reads the .bin from /lib/firmware/uwe5622 (its Makefile) and the
# .ini from /lib/firmware (unisocwifi/rf_marlin3.c).
define UWE5622_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0644 $(UWE5622_DL_DIR)/wcnmodem.bin \
		$(TARGET_DIR)/lib/firmware/uwe5622/wcnmodem.bin
	$(INSTALL) -D -m 0644 $(UWE5622_DL_DIR)/wifi_2355b001_1ant.ini \
		$(TARGET_DIR)/lib/firmware/wifi_2355b001_1ant.ini
endef

$(eval $(kernel-module))
$(eval $(generic-package))
