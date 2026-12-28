"""A C++ toolchain that compiles nothing."""

load("@rules_cc//cc/common:cc_common.bzl", "cc_common")
load("@rules_cc//cc/toolchains:cc_toolchain_config_info.bzl", "CcToolchainConfigInfo")

def _no_compiler_impl(ctx):
    return cc_common.create_cc_toolchain_config_info(
        ctx = ctx,
        toolchain_identifier = "android-" + ctx.attr.abi,
        target_system_name = ctx.attr.abi,
        target_cpu = ctx.attr.abi,
        target_libc = "none",
        compiler = "none",
        abi_version = ctx.attr.abi,
        abi_libc_version = "none",
    )

no_compiler = rule(
    implementation = _no_compiler_impl,
    attrs = {"abi": attr.string(mandatory = True)},
    provides = [CcToolchainConfigInfo],
)
