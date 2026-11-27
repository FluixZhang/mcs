import { useCallback, useRef, useState } from 'react';
import type { MutableRefObject } from 'react';
import type { AdditionTask } from '../modAdditionsTypes';
import type { BatchView } from './batchTypes';
import { isBatchActivePhase } from './additionsApi';
import type { PlanSource } from './useAdditionPlanPolling';

interface UseManualUploadParams {
  base: string;
  batch: BatchView | null;
  batchInFlightAction: string | null;
  isBatchUnknownLocked: boolean;
  committing: boolean;
  commitLocked: boolean;
  togglingDeps: boolean;
  mountedRef: MutableRefObject<boolean>;
  epochRef: MutableRefObject<number>;
  busyRef: MutableRefObject<boolean>;
  committingRef: MutableRefObject<boolean>;
  commitLockedRef: MutableRefObject<boolean>;
  togglingDepsRef: MutableRefObject<boolean>;
  planSourceRef: MutableRefObject<PlanSource>;
  onActiveBatchBlocked: (message: string) => void;
  onUploadTaskStarted: (task: AdditionTask, currentEpoch: number) => void;
}

export function useManualUpload({
  base,
  batch,
  batchInFlightAction,
  isBatchUnknownLocked,
  committing,
  commitLocked,
  togglingDeps,
  mountedRef,
  epochRef,
  busyRef,
  committingRef,
  commitLockedRef,
  togglingDepsRef,
  planSourceRef,
  onActiveBatchBlocked,
  onUploadTaskStarted,
}: UseManualUploadParams) {
  const [selectedFile, setSelectedFile] = useState<File | null>(null);
  const [uploadProgress, setUploadProgress] = useState(0);
  const [uploading, setUploading] = useState(false);
  const [uploadError, setUploadError] = useState('');
  const fileInputRef = useRef<HTMLInputElement>(null);
  const xhrRef = useRef<XMLHttpRequest | null>(null);

  const abortUpload = useCallback(() => {
    if (xhrRef.current) {
      xhrRef.current.abort();
      xhrRef.current = null;
    }
  }, []);

  const resetUpload = useCallback(() => {
    setSelectedFile(null);
    setUploadError('');
    setUploadProgress(0);
    if (fileInputRef.current) {
      fileInputRef.current.value = '';
    }
  }, []);

  const handleFileSelect = useCallback((file?: File | null) => {
    if (!file) return;
    if (!file.name.toLowerCase().endsWith('.jar')) {
      setUploadError('仅允许上传 .jar 模组文件');
      setSelectedFile(null);
      return;
    }
    if (file.size > 256 * 1024 * 1024) {
      setUploadError('文件大小超出 256 MiB 限制');
      setSelectedFile(null);
      return;
    }
    setSelectedFile(file);
    setUploadError('');
  }, []);

  const handleUploadSubmit = () => {
    if (
      !selectedFile ||
      busyRef.current ||
      uploading ||
      committingRef.current ||
      committing ||
      commitLockedRef.current ||
      commitLocked ||
      togglingDepsRef.current ||
      togglingDeps ||
      isBatchUnknownLocked ||
      batchInFlightAction !== null
    ) {
      return;
    }

    if (isBatchActivePhase(batch?.phase)) {
      onActiveBatchBlocked('请先完成或取消正在添加的模组，再上传文件');
      return;
    }

    busyRef.current = true;
    planSourceRef.current = 'upload';
    const currentEpoch = epochRef.current;

    setUploading(true);
    setUploadError('');
    setUploadProgress(0);

    if (xhrRef.current) {
      xhrRef.current.abort();
    }
    const xhr = new XMLHttpRequest();
    xhrRef.current = xhr;
    xhr.open('POST', `${base}/upload`);
    xhr.withCredentials = true;
    xhr.setRequestHeader('X-MCS-Request', '1');

    xhr.upload.onprogress = event => {
      if (event.lengthComputable && mountedRef.current && epochRef.current === currentEpoch) {
        setUploadProgress(Math.round((event.loaded / event.total) * 100));
      }
    };

    xhr.onload = () => {
      if (!mountedRef.current || epochRef.current !== currentEpoch) return;
      busyRef.current = false;
      setUploading(false);

      if (xhr.status < 200 || xhr.status >= 300) {
        let msg = '上传检验未确认';
        try {
          const body = JSON.parse(xhr.responseText);
          if (body?.message) msg = body.message;
        } catch {
          /* unknown outcome */
        }
        setUploadError(`${msg}（服务端可能已接收并启动任务，请检查任务状态，切勿盲目重复上传）`);
        return;
      }

      try {
        const task: AdditionTask = JSON.parse(xhr.responseText);
        onUploadTaskStarted(task, currentEpoch);
      } catch {
        setUploadError('响应解析失败，但后台可能已接收并启动检查任务，请查看任务状态，切勿重复上传');
      }
    };

    xhr.onerror = () => {
      if (!mountedRef.current || epochRef.current !== currentEpoch) return;
      busyRef.current = false;
      setUploading(false);
      setUploadError('网络连接中断，操作结果待核实（服务端可能已收完并启动检验任务，请检查任务状态，切勿盲目重复提交）');
    };

    xhr.onabort = () => {
      if (!mountedRef.current || epochRef.current !== currentEpoch) return;
      busyRef.current = false;
      setUploading(false);
    };

    const formData = new FormData();
    formData.append('file', selectedFile);
    xhr.send(formData);
  };

  return {
    selectedFile,
    uploadProgress,
    uploading,
    uploadError,
    fileInputRef,
    handleFileSelect,
    handleUploadSubmit,
    resetUpload,
    abortUpload,
  };
}
