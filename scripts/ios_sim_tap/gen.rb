require 'xcodeproj'
p = Xcodeproj::Project.new('UITap.xcodeproj')
t = p.new_target(:ui_test_bundle, 'UITap', :ios, '16.0')
t.add_file_references([p.main_group.new_file('Tap.swift')])
t.build_configurations.each do |c|
  c.build_settings.merge!('PRODUCT_BUNDLE_IDENTIFIER'=>'dev.uitap','SWIFT_VERSION'=>'5.0','GENERATE_INFOPLIST_FILE'=>'YES','CODE_SIGN_IDENTITY'=>'-','CODE_SIGNING_ALLOWED'=>'YES','CODE_SIGN_STYLE'=>'Manual','DEVELOPMENT_TEAM'=>'')
end
p.save
s = Xcodeproj::XCScheme.new
s.add_build_target(t); s.add_test_target(t)
s.save_as('UITap.xcodeproj','UITap')
