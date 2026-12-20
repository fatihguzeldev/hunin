ARGV.pop
project = JSON.parse(File.read(File.join(__dir__, 'project.json'), encoding: 'UTF-8'))
require 'bundler/setup' if project.fetch('bundle')
$LOAD_PATH.unshift(*project.fetch('sources'))
load project['bootstrap'] if project['bootstrap']
