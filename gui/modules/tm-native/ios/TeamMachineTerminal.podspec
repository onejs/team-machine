require 'json'

package = JSON.parse(File.read(File.join(__dir__, '..', 'package.json')))

Pod::Spec.new do |s|
  s.name = 'TeamMachineTerminal'
  s.version = package['version']
  s.summary = 'Team Machine Ghostty terminal view'
  s.license = package['license']
  s.author = package['author']
  s.homepage = package['homepage']
  s.source = { :git => 'https://github.com/tamagui/team-machine.git' }
  s.platforms = { :ios => '17.0' }
  s.swift_version = '5.9'
  s.static_framework = true
  s.source_files = 'GhosttyTerminalView.swift', 'Ghostty/**/*.swift'
  s.vendored_frameworks = 'Frameworks/GhosttyKit.xcframework'
  s.pod_target_xcconfig = { 'DEFINES_MODULE' => 'YES' }
end
