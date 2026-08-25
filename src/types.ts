export type JobState =
  | "no_device"
  | "ready"
  | "scanning"
  | "review"
  | "importing"
  | "paused"
  | "completed"
  | "cancelled"
  | "error";

export interface DeviceSummary {
  key: string;
  pnpId: string;
  friendlyName: string;
  manufacturer?: string;
  model?: string;
  serialNumber?: string;
  connected: boolean;
}

export interface SourceFolder {
  objectId: string;
  storageKey: string;
  storageName: string;
  relativePath: string;
  displayName: string;
  selectedByDefault: boolean;
  hasChildren: boolean;
}

export interface ScanRequest {
  deviceKey: string;
  selectedFolders: SourceFolder[];
  includeImages: boolean;
  includeVideos: boolean;
  destinationRoot: string;
}

export interface PlanSummary {
  planId: string;
  deviceKey: string;
  destinationRoot: string;
  mediaCount: number;
  totalBytes: number;
  unknownSizeCount: number;
  alreadyImportedCount: number;
  collisionCount: number;
}

export interface JobSnapshot {
  jobId: string;
  state: JobState;
  deviceKey: string;
  currentFile?: string;
  completedFiles: number;
  totalFiles: number;
  completedBytes: number;
  totalBytes: number;
  bytesPerSecond: number;
  etaSeconds?: number;
  failedFiles: number;
  message?: string;
}

export interface ImportFailure {
  jobId: string;
  objectId: string;
  sourcePath: string;
  operation: string;
  errorCode?: string;
  message: string;
  retryable: boolean;
  attempts: number;
}

export type ScanEvent =
  | { event: "started"; data: { operationId: string } }
  | {
      event: "progress";
      data: {
        foldersScanned: number;
        objectsScanned: number;
        mediaFound: number;
        bytesFound: number;
      };
    }
  | { event: "completed"; data: { summary: PlanSummary } }
  | { event: "device_disconnected"; data: { message: string } }
  | { event: "failed"; data: { message: string } };

export type ImportEvent =
  | { event: "started"; data: { job: JobSnapshot } }
  | { event: "progress"; data: { job: JobSnapshot } }
  | { event: "file_failed"; data: { failure: ImportFailure } }
  | { event: "paused"; data: { job: JobSnapshot } }
  | { event: "completed"; data: { job: JobSnapshot } }
  | { event: "cancelled"; data: { job: JobSnapshot } }
  | { event: "device_disconnected"; data: { job: JobSnapshot } }
  | { event: "failed"; data: { job: JobSnapshot; message: string } };

export interface FolderNode extends SourceFolder {
  depth: number;
  expanded: boolean;
  loading: boolean;
}

