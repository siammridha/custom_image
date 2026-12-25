################################################################################
#
# gutenprint-l130: printer driver of the Epson L130
#
################################################################################

GUTENPRINT_L130_VERSION = 5.3.5
GUTENPRINT_L130_SITE = https://downloads.sourceforge.net/project/gimp-print/gutenprint-5.3/$(GUTENPRINT_L130_VERSION)
GUTENPRINT_L130_SOURCE = gutenprint-$(GUTENPRINT_L130_VERSION).tar.xz
GUTENPRINT_L130_LICENSE = GPL-2.0+
GUTENPRINT_L130_LICENSE_FILES = COPYING
GUTENPRINT_L130_DEPENDENCIES = cups host-pkgconf

# xmli18n-tmp.h is made by running a program just built for the device, and
# is only used for translations: leave it empty.
define GUTENPRINT_L130_NO_XMLI18N
	$(SED) 's|^\t\./extract-strings .*|\t: > $$@.tmp|' $(@D)/src/xml/Makefile.in
endef
GUTENPRINT_L130_POST_PATCH_HOOKS += GUTENPRINT_L130_NO_XMLI18N

GUTENPRINT_L130_CONF_ENV = \
	ac_cv_path_CUPS_CONFIG=$(STAGING_DIR)/usr/bin/cups-config
GUTENPRINT_L130_CONF_OPTS = \
	--disable-libgutenprintui2 \
	--disable-samples \
	--without-doc \
	--without-gimp2 \
	--disable-escputil \
	--disable-test \
	--disable-testpattern \
	--disable-nls \
	--with-cups=/usr \
	--disable-cups-ppds

# Keep only the L130: the Epson driver and color modules, the L130's line in the
# printer list, and the files its model (80) refers to (each file names the
# others it needs), and the black ink its code opens by name. The dither matrices
# are picked by resolution: all three.
# Its PPD is board/wyse/printer/l130.ppd.
define GUTENPRINT_L130_ONLY_L130
	cd $(TARGET_DIR)/usr && \
	find lib/gutenprint/5.3/modules -type f ! -name 'print-escp2.so' \
		! -name 'color-traditional.so' -exec rm -f {} + && \
	cd share/gutenprint/5.3/xml && \
	$(SED) '/<printer /{/driver="escp2-l130"/!d}' printers/escp2.xml && \
	keep="printers/escp2.xml $$(ls papers/*.xml dither/*.xml)" && \
	todo="escp2/model/model_80.xml escp2/inks/defaultblack.xml" && \
	while [ -n "$$todo" ]; do \
		keep="$$keep $$todo"; \
		todo=$$(cat $$todo | grep -o '"escp2/[A-Za-z0-9_./-]*\.xml"' | tr -d '"' | sort -u | \
			while read -r f; do case " $$keep " in *" $$f "*) ;; *) echo $$f ;; esac; done); \
	done && \
	find . -type f | sed 's|^\./||' | while read -r f; do \
		case " $$(echo $$keep) " in *" $$f "*) ;; *) rm -f "$$f" ;; esac; \
	done && \
	find . -type d -empty -delete
	rm -rf $(TARGET_DIR)/usr/share/gutenprint/doc $(TARGET_DIR)/usr/bin/cups-calibrate \
		$(TARGET_DIR)/usr/sbin/cups-genppd*
endef
GUTENPRINT_L130_POST_INSTALL_TARGET_HOOKS += GUTENPRINT_L130_ONLY_L130

$(eval $(autotools-package))
