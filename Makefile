# Build one device's image:  make MODEL=3040 DEVICE=config/devices/shop-01
#   (MODEL 3040, 5020 or opi-zero3; DEVICE is the device's file, see config/README)
# Development build by default (extra BusyBox commands, busybox-dev.fragment,
# root shell on the monitor). Production build:  ... PROD=1
# Or run ./build.sh, which builds every device file.
# Other Buildroot goals:  make MODEL=3040 menuconfig / linux-menuconfig / ...
# Output image:           $(OUT)/images/disk.img (kept off the virtiofs workspace)
MODELS := 3040 5020 opi-zero3
ifeq ($(filter $(MODELS),$(MODEL)),)
$(error Set MODEL to one of: $(MODELS)  (e.g. make MODEL=3040))
endif
BR  := $(CURDIR)/buildroot
EXT := $(CURDIR)/external
# One output folder per model (different kernels); downloads are shared.
OUT := $(or $(WYSE_OUT),/home/vscode/wyse-build/output-$(MODEL))
DL  := $(or $(WYSE_DL),/home/vscode/wyse-build/dl)
# Packages built at the same time (each uses up to BR2_JLEVEL cores). No new
# package starts while the load is above the number of cores.
JOBS ?= 6
# Run Buildroot as a top-level make (as a sub-make it corrupts its
# generated br2-external files).
# XZ_DEFAULTS=-T1: xz unpacks with one thread. With threads, one gcc archive
# took 1.35 GB of RAM (66 MB with one); three at once ran out of memory.
# WYSE_DEVICE: the device file, for post-build.sh. Not in the config like the
# model: the config is made once per model, the device changes every build.
BRMAKE = env -u MAKELEVEL -u MAKEFLAGS -u MFLAGS BR2_DL_DIR=$(DL) XZ_DEFAULTS=-T1 \
	WYSE_DEVICE=$(if $(DEVICE),$(abspath $(DEVICE))) \
	make -j$(JOBS) -l$(shell nproc) -C $(BR) BR2_EXTERNAL=$(EXT) O=$(OUT)
GOALS := $(or $(MAKECMDGOALS),all)
PATCH := $(CURDIR)/patches/buildroot-wyse.patch
# The model's config: wyse_defconfig plus the CPU and board settings
# (buildroot-<model>.config, else buildroot-x86.config), the kernel fragment, the
# model name passed to post-build.sh, and BusyBox's fragments (development,
# and busybox-<model>.fragment).
empty :=
space := $(empty) $(empty)
DEFCONFIG := $(OUT)/wyse-$(MODEL)_defconfig
BOARDCONF := $(or $(wildcard $(EXT)/board/wyse/buildroot-$(MODEL).config),$(EXT)/board/wyse/buildroot-x86.config)
# Development builds copy busybox-dev.fragment here; production builds (PROD=1) leave
# it empty. Written only when it changes: a newer file makes
# Buildroot rebuild BusyBox.
BBFRAG := $(OUT)/busybox-build.fragment
bb_fragment = mkdir -p $(OUT) && \
	$(if $(filter 1,$(PROD)),printf '',cat $(EXT)/board/wyse/busybox-dev.fragment) \
		> $(BBFRAG).new && \
	{ cmp -s $(BBFRAG).new $(BBFRAG) && rm $(BBFRAG).new || mv $(BBFRAG).new $(BBFRAG); }
model_defconfig = mkdir -p $(OUT) && \
	{ cat $(EXT)/configs/wyse_defconfig $(BOARDCONF); \
	  echo 'BR2_LINUX_KERNEL_CONFIG_FRAGMENT_FILES="$$(BR2_EXTERNAL_WYSE_PATH)/board/wyse/linux.fragment $$(BR2_EXTERNAL_WYSE_PATH)/board/wyse/linux-$(MODEL).fragment"'; \
	  echo 'BR2_ROOTFS_POST_SCRIPT_ARGS="$(MODEL)"'; \
	  echo 'BR2_PACKAGE_BUSYBOX_CONFIG_FRAGMENT_FILES="$(BBFRAG)$(addprefix $(space),$(wildcard $(EXT)/board/wyse/busybox-$(MODEL).fragment))"'; \
	  echo 'BR2_TARGET_GENERIC_ISSUE="wyse-$(MODEL)"'; } > $(DEFCONFIG) && \
	$(BRMAKE) defconfig BR2_DEFCONFIG=$(DEFCONFIG)

.PHONY: $(GOALS)
$(firstword $(GOALS)):
	@# buildroot/ is a git submodule (Buildroot 2026.08.2, unchanged). Our
	@# edits to it are in patches/buildroot-wyse.patch: applied here before
	@# Buildroot runs and taken out again when it ends (also when it fails),
	@# so buildroot/ shows no changes between builds.
	@test -f $(BR)/Makefile || git -C $(CURDIR) submodule update --init buildroot
	@test -f $(CURDIR)/epson-l130/Cargo.toml || git -C $(CURDIR) submodule update --init epson-l130
	@git -C $(BR) apply --reverse --check $(PATCH) 2>/dev/null || \
		{ echo "Applying $(notdir $(PATCH))"; git -C $(BR) apply $(PATCH); }
	@trap 'git -C $(BR) apply --reverse $(PATCH)' EXIT; \
	$(bb_fragment) && \
	$(if $(filter defconfig,$(GOALS)),$(model_defconfig), \
	{ [ $(OUT)/.config -nt $(EXT)/configs/wyse_defconfig -a $(OUT)/.config -nt $(BOARDCONF) ] || { $(model_defconfig); }; } && \
	$(BRMAKE) $(filter-out all,$(GOALS)))

$(wordlist 2,99,$(GOALS)):
	@:
