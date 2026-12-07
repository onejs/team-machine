const fs = require('node:fs')
const path = require('node:path')

// a pod's `spm_dependency` adds the swift package to that pod's target only. our
// pods build as static libraries, which never link their package products, so the
// app fails to link with the package's symbols missing (react-native warns about
// this and suggests dynamic frameworks). this post_install snippet adds every
// pod-declared package product to the app target as well, so the podspec stays
// the one place a package and its pin are declared. it reads react-native's
// SPM manager directly: the dependency list and add_spm_to_target are private.
const MARKER = '# [team-machine] link pod swift packages into the app'

const RUBY_PATCH = `
    ${MARKER}
    # spm pods share a build-products directory; an umbrella claims every header there.
    spm_pods = SPM.instance_variable_get(:@dependencies_by_pod)
    installer.pod_targets.each do |pod_target|
      next unless spm_pods.key?(pod_target.pod_name)
      module_map = pod_target.module_map_path
      next unless File.exist?(module_map)
      source = File.read(module_map).sub('umbrella header', 'header')
      source = source.gsub(/\\s*module \\* \\{ export \\* \\}/, '')
      File.write(module_map, source)
    end
    # static package products (FluidAudio) are already merged into the declaring pod's
    # static archive, so linking them into the app again duplicates every symbol.
    static_products = ['FluidAudio']
    pod_packages = spm_pods.values.flatten.map do |dep|
      dep.merge(products: dep[:products] - static_products)
    end.reject { |dep| dep[:products].empty? }
    unless pod_packages.empty?
      installer.aggregate_targets.each do |aggregate_target|
        project = aggregate_target.user_project
        aggregate_target.user_targets.each do |target|
          pod_packages.each do |dep|
            SPM.send(:add_spm_to_target, project, target, dep[:url], dep[:requirement], dep[:products])
          end
          target.package_product_dependencies.each do |ref|
            next if target.frameworks_build_phase.files.any? { |file| file.product_ref == ref }
            file = project.new(Xcodeproj::Project::Object::PBXBuildFile)
            file.product_ref = ref
            target.frameworks_build_phase.files << file
          end
          # a dynamic package product (RoyalVNCKit) is linked as @rpath/<name>.framework, so
          # it must also be embedded or dyld aborts the app at launch ("Library not loaded").
          embed = target.copy_files_build_phases.find { |phase| phase.symbol_dst_subfolder_spec == :frameworks } ||
            target.new_copy_files_build_phase('Embed Frameworks')
          embed.symbol_dst_subfolder_spec = :frameworks
          target.package_product_dependencies.each do |ref|
            next if embed.files.any? { |file| file.product_ref == ref }
            file = project.new(Xcodeproj::Project::Object::PBXBuildFile)
            file.product_ref = ref
            file.settings = { 'ATTRIBUTES' => ['CodeSignOnCopy', 'RemoveHeadersOnCopy'] }
            embed.files << file
          end
          phase_name = '[Team Machine] Use bundled Swift packages on simulator'
          phase = target.shell_script_build_phases.find { |existing| existing.name == phase_name } ||
            target.new_shell_script_build_phase(phase_name)
          phase.input_paths = ['$(TARGET_BUILD_DIR)/$(EXECUTABLE_PATH)']
          phase.always_out_of_date = '1'
          phase.shell_script = <<~'SH'
            set -eu
            [ "$PLATFORM_NAME" = iphonesimulator ] || exit 0
            # xcode prepends a derived-data runpath even when the app embeds the packages.
            package_frameworks="$BUILT_PRODUCTS_DIR/PackageFrameworks"
            executable="$TARGET_BUILD_DIR/$EXECUTABLE_PATH"
            for binary in "$executable" "$executable.debug.dylib"; do
              [ -f "$binary" ] || continue
              commands=$(xcrun otool -l "$binary")
              if printf '%s\\n' "$commands" | grep -Fq "path $package_frameworks (offset "; then
                xcrun install_name_tool -delete_rpath "$package_frameworks" "$binary"
              fi
            done
          SH
        end
        project.save
      end
    end
`

function injectIntoPodfile(podfile) {
  if (podfile.includes(MARKER)) return podfile
  const match = podfile.match(/post_install\s+do\s+\|installer\|/)
  if (!match) throw new Error('[with-ios-pod-swift-packages] no post_install block in Podfile')
  const insertAt = match.index + match[0].length
  return podfile.slice(0, insertAt) + '\n' + RUBY_PATCH + podfile.slice(insertAt)
}

module.exports = { injectIntoPodfile }
