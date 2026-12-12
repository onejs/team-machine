import { ProjectFolder } from '../../../../macos/native/ProjectFolderHost/ProjectFolder.swift'

export function chooseProjectFolder(): Promise<string> {
  return ProjectFolder.choose()
}
