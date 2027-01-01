use axum::Json;
use utoipa::OpenApi;

use crate::response::PaginationMeta;
use crate::routes::catalog_links_routes::{ProductModifierGroupLinksDto, SetProductModifierGroupsRequest};
use crate::routes::catalog_routes::{CreateProductRequest, CreateProductWithRecipeRequest, InlineRecipeInput, ProductDto, UpdateProductRequest};
use crate::routes::catalog_variant_routes::{CreateProductVariantRequest, ProductVariantDto, UpdateProductVariantRequest};
use crate::routes::inventory_item_routes::{CreateInventoryItemRequest, InventoryItemDto, UpdateInventoryItemRequest};
use crate::routes::inventory_lot_routes::{InventoryLotDto, InventoryLotSummaryDto, LotWriteOffDto, LotWriteOffRequest};
use crate::routes::master_courier_routes::{CourierDto, CreateCourierRequest, UpdateCourierRequest};
use crate::routes::master_extra_routes::{ExpenseCategoryDto, SupplierDto, WasteReasonDto};
use crate::routes::master_misc_routes::{DeliveryZoneDto, UnitConversionDto};
use crate::routes::master_payment_routes::PaymentMethodDto;
use crate::routes::master_routes::{CategoryDto, StorageLocationDto, UnitDto, WarehouseDto};
use crate::routes::modifier_routes::{CreateModifierGroupRequest, ModifierDto, ModifierGroupDto, UpdateModifierGroupRequest, UpsertModifierRequest};
use crate::routes::order_dto::{
    AddOrderPaymentRequest, CreateOrderRequest, OrderDto, OrderItemDto, OrderItemInput,
    OrderItemModifierDto, OrderPaymentDto, TransitionOrderStatusRequest,
    UpdateOrderDeliveryRequest, VerifyPaymentRequest, VoidOrRefundOrderRequest,
};
use crate::routes::po_quota_routes::{PoQuotaDto, UpsertPoQuotaRequest};
use crate::routes::production_dto::{
    BatchLinkedOrderDto, BatchMovementDto, BatchStockCheckDto, BatchStockItemDto,
    BatchSubCandidateDto, BatchSubstitutionDto, CompleteProductionBatchRequest,
    CreateProductionBatchRequest, LinkedOrderInput, ProductionBatchDetailDto, ProductionBatchDto,
    ProductionBatchSummaryDto, ProductionLinkablePoDto, ProductionRecipeContextDto,
    ProductionRecipeIngContextDto, UpdateProductionBatchRequest,
};
use crate::routes::production_shortage_routes::{
    MaterialShortageDto, MaterialShortageItemDto, ShortageContributingOrderDto,
};
use crate::routes::public_storefront_dto::{
    CreatePublicOrderRequest, GuestPaymentProofRequest, GuestPaymentProofUploadUrlRequest,
    GuestProofUploadUrlDto, PoSlotDayDto, PublicDeliveryZoneDto, PublicModifierDto,
    PublicModifierGroupDto, PublicOrderCreatedDto, PublicOrderItemDto, PublicOrderPaymentDto,
    PublicOrderStatusDto, PublicOutletDto, PublicPaymentMethodDto, PublicProductDto,
    PublicStorefrontDto, PublicVariantDto,
};
use crate::routes::purchase_routes::{
    CreatePurchaseRequest, PurchaseOrderDto, PurchaseOrderItemInput, PurchaseSummaryDto,
};
use crate::routes::recipe_dto::{
    ActivateRecipeRequest, CloneRecipeRequest, RecipeDto, RecipeHistoryDto,
    RecipeHistoryEventDto, RecipeIngredientDto, RecipeSummaryDto, RecipeVersionNodeDto,
    ToggleRecipeActiveRequest, UpsertRecipeRequest,
};
use crate::routes::shift_routes::{CashierShiftDto, CloseShiftRequest, OpenShiftRequest};
use crate::routes::tenant_customer_routes::TenantCustomerRefDto;
use crate::routes::{auth, health, media};
use crate::services::alerts_service::{InventoryAlertItemDto, InventoryAlertsDto};
use crate::services::auth_service::{
    AuthUserDto, LoginRequest, RefreshRequest, RegisterRequest, RegisterResponse, TokenPair,
    UserTenantMembershipDto,
};
use crate::services::billing_service::{BillingCheckoutDto, SubscriptionPlanDto};
use crate::services::capex_service::{CapexAssetDto, CreateCapexRequest, UpdateCapexRequest};
use crate::services::catalog_availability_service::{
    CheckAvailabilityRequest, VariantAvailabilityDto,
};
use crate::services::cockpit_analytics_types::{
    CashOutSegmentDto, ChannelMixItemDto, CockpitPeriodDto, LastCompletedOrderHintDto,
    LotHealthSegmentDto, NextPayableDueDto, PaymentMethodMixItemDto, PoPipelineStageDto,
    ProductionSummaryDto, RevenueSeriesPointDto,
};
use crate::services::cockpit_drilldown_service::{
    CockpitDrilldownDto, DrilldownCashRowDto, DrilldownOrderRowDto, DrilldownPaymentRowDto,
};
use crate::services::cockpit_service::{
    CockpitAlertsSummaryDto, OutletCockpitSummaryDto, OwnerCockpitDto, TopSkuProfitDto,
};
use crate::services::customer_hybrid_service::{
    CustomerOrderSummaryDto, CustomerSavedTenantDto, DirectoryOutletDto, SaveCustomerTenantRequest,
};
use crate::services::device_token_service::{DeviceTokenDto, RegisterDeviceTokenRequest};
use crate::services::entitlement_types::{
    FeatureModuleDto, PlanEntitlementDto, ResolvedTenantEntitlementDto, TenantDependencyFlagsDto,
    TenantEntitlementsOverviewDto, UpdatePlanEntitlementsRequest, UpsertPlanEntitlementItem,
    UpsertTenantOverrideRequest,
};
use crate::services::gateway_recon_types::{
    CreateSettlementItemV2, CreateSettlementV2Request, CsvPreviewRowDto, CsvSettlementPreviewDto,
    GatewayReconItemDetailDto, GatewayReconSettlementDetailDto, GatewayReconSettlementDto,
    GatewayReconSummaryDto, ImportSettlementCsvRequest, ReconClearingAgingDto,
    ReconDailyPointDto, ReconProviderBreakdownDto, ReverseSettlementRequest,
    UnsettledGatewayPaymentDto,
};
use crate::services::gl_types::{
    AccountMappingRuleDto, ActivateCutoverRequest, AssetDepreciationRunDto, ChartOfAccountDto,
    CreateAccountRequest, CreateGatewaySettlementRequest, CreateJournalRequest,
    CreateReceivableRequest, CreateRecurringExpenseRequest, CustomerReceivableDto,
    CutoverSummaryDto, FiscalPeriodDto, GatewaySettlementDto, InventoryGlReconciliationDto,
    JournalEntryDto, JournalLineDto, JournalLineInputDto, PayReceivableRequest,
    RecurringExpenseDto, RunDepreciationRequest, SettlementItemInputDto, TrialBalanceRowDto,
    UpsertMappingRuleRequest,
};
use crate::services::hr_full_types::{
    CashAdvanceDto, CreateAdjustmentRunRequest, CreateCashAdvanceRequest, CreateLeaveRequest,
    CreateLeaveTypeRequest, CreateOvertimeRequest, CreatePayrollComponentRequest,
    CreatePayrollRunRequest, CreateTaxTerBracketRequest, LeaveRequestDto, LeaveTypeDto,
    OvertimeRequestDto, PayrollComponentDto, PayrollItemDto, PayrollRunDetailDto, PayrollRunDto,
    RequestDecisionInput, TaxTerBracketDto, UpdatePayrollComponentRequest,
};
use crate::services::hr_types::{
    AttendanceLogDto, CreateEmployeeRequest, CreateKioskDeviceRequest, CreatePublicHolidayRequest,
    DepartmentDto, EmployeeDto, EmployeeQrTokenDto, EmployeeScheduleDto, JobPositionDto,
    KioskClockRequest, KioskClockResultDto, KioskDeviceCreatedDto, KioskDeviceDto,
    KioskScheduleEntryDto, ManualAttendanceRequest, PublicHolidayDto, UpdateEmployeeRequest,
    UpsertDepartmentRequest, UpsertEmployeeScheduleRequest, UpsertJobPositionRequest,
    UpsertWorkShiftTemplateRequest, WorkShiftTemplateDto,
};
use crate::services::finance_service::{
    CashLedgerCategoryBreakdownDto, CashLedgerDailyPointDto, CashLedgerEntryDto,
    CashLedgerKindBreakdownDto, CashLedgerSummaryDto, CreateCashLedgerRequest, ProfitAndLossDto,
    ReverseCashLedgerRequest,
};
use crate::services::import_service::ImportJobDto;
use crate::services::member_service::{MemberDto, PrivacyRequestDto};
use crate::services::notification_service::{
    NotificationLogDto, OrderNotificationResultDto, SendOrderNotificationRequest,
};
use crate::services::operational_pulse_service::{
    OperationalPulseDto, PulseAlertItemDto, PulsePickupItemDto, PulseProductionItemDto,
    PulseShiftDto, PulseStatusCountDto,
};
use crate::services::opname_service::{
    CreateOpnameLineInput, CreateOpnameRequest, PostOpnameRequest, StockOpnameDto,
    StockOpnameLineDto, StockOpnameSummaryDto, UpdateOpnameRequest,
};
use crate::services::payable_service::{
    RecordSupplierPaymentRequest, SupplierPayableDto, SupplierPayablesSummaryDto, SupplierPaymentDto,
};
use crate::services::payment_gateway_service::{
    PaymentGatewayMetadataDto, WebhookTokenRotationDto,
};
use crate::services::pos_sync_types::{
    PosSyncBatchData, PosSyncBatchRequest, PosSyncEventInput, PosSyncEventResultDto, PosSyncLotDto,
    PosSyncPullData,
};
use crate::services::promotion_service::{
    CreatePromotionRequest, PromotionDto, PublicPromotionDto, UpdatePromotionRequest,
};
use crate::services::queue_service::{PublicQueueBoardDto, PublicQueueItemDto};
use crate::services::recipe_hpp_context::{
    RecipeHppContextDto, RecipeHppIngredientContextDto, RecipeHppQuoteOptionDto,
    RecipeHppSubCandidateDto, RecipeHppVariantOptionDto,
};
use crate::services::recipe_hpp_types::{
    ExpandedLineDto, HppChannelPreviewDto, HppCostDriverDto, HppSimulateInput, HppSimulationDto,
    RecipeIngredientInput,
};
use crate::services::gl_update_service::{
    AccountLedgerLineDto, GatewaySettlementDetailDto, GatewaySettlementItemDto,
    UpdateAccountRequest, UpdateReceivableRequest, UpdateRecurringExpenseRequest,
};
use crate::services::hr_org_mutation_service::{
    UpdateDepartmentRequest, UpdateJobPositionRequest, UpdatePublicHolidayRequest,
    UpdateWorkShiftTemplateRequest,
};
use crate::services::hr_policy_mutation_service::{
    UpdateLeaveTypeRequest, UpdateTaxTerBracketRequest,
};
use crate::services::report_hub_service::{
    HrReportDto, HrReportRowDto, InventoryExpiringLotDto, InventoryReportDto,
    SalesChannelBreakdownDto, SalesReportDto, SalesReportPointDto, SalesTopSkuDto,
};
use crate::services::report_schedule_service::{
    CreateReportScheduleRequest, ReportScheduleDto, UpdateReportScheduleRequest,
};
use crate::services::shift_summary_service::ShiftSummaryDto;
use crate::services::tenant_service::{OutletDto, TenantProfileDto};
use crate::services::transfer_service::{
    CreateTransferItemInput, CreateTransferRequest, ReceiveTransferItemInput,
    ReceiveTransferRequest, StockTransferDto, StockTransferItemDto, StockTransferSummaryDto,
    UpdateTransferRequest,
};
use crate::services::waste_analytics_service::{WasteAnalyticsDto, WasteReasonBreakdownDto};
use crate::services::product_plan_bep_service::{BepCapexAssetOptionDto, BepDefaultsDto, BepPreviewRequest, BepRecurringItemDto, BepScenarioConfigDto};
use crate::services::product_plan_promote_service::{PromotePlanRequest, PromotePlanResponseDto};
use crate::services::product_plan_sim_service::SimulatePlanRequest;
use crate::services::product_plan_types::{
    CloneScenarioRequest, CreateProductPlanRequest, PlanLineInputDto, ProductPlanDetailDto,
    ProductPlanLineDto, ProductPlanScenarioDto, ProductPlanSummaryDto, UpdateProductPlanRequest,
    UpsertScenarioRequest,
};
use crate::services::item_substitution_service::{ItemSubstitutionMembershipDto, ItemSubstitutionMembershipInput};
use crate::services::substitution_group_service::{CreateSubstitutionGroupRequest, SubstitutionGroupDto, SubstitutionGroupMemberPreviewDto, UpdateSubstitutionGroupRequest};
use crate::services::supplier_price_types::{CreateSupplierItemPriceRequest, ItemPriceIntelligenceDto, PoPriceStatsDto, SubstitutionAlternativeDto, SupplierItemPriceDto, UpdateSupplierItemPriceRequest};

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Craftelist API",
        version = "0.1.0",
        description = "Multi-Tenant Bakery SaaS & Omnichannel POS API"
    ),
    paths(
        health::live,
        health::ready,
        auth::register,
        auth::login,
        auth::refresh,
        auth::logout,
        auth::me,
        media::public_media_upload_url,
        media::private_asset_upload_url,
        media::private_asset_signed_url
    ),
    components(schemas(
        PaginationMeta,
        health::HealthStatus,
        RegisterRequest,
        LoginRequest,
        RefreshRequest,
        TokenPair,
        AuthUserDto,
        UserTenantMembershipDto,
        RegisterResponse,
        auth::MeResponse,
        media::PublicMediaUploadRequest,
        media::PrivateAssetUploadRequest,
        media::PresignedUploadResponse,
        media::SignedGetResponse,
        TenantProfileDto,
        OutletDto,
        PoSlotDayDto,
        MemberDto,
        WarehouseDto,
        StorageLocationDto,
        CategoryDto,
        UnitDto,
        UnitConversionDto,
        SupplierDto,
        WasteReasonDto,
        PaymentMethodDto,
        ExpenseCategoryDto,
        DeliveryZoneDto,
        CourierDto,
        CreateCourierRequest,
        UpdateCourierRequest,
        ImportJobDto,
        SubscriptionPlanDto,
        BillingCheckoutDto,
        PaymentGatewayMetadataDto,
        WebhookTokenRotationDto,
        PrivacyRequestDto,
        InventoryItemDto,
        CreateInventoryItemRequest,
        UpdateInventoryItemRequest,
        ProductDto,
        CreateProductRequest,
        UpdateProductRequest,
        ProductModifierGroupLinksDto,
        SetProductModifierGroupsRequest,
        InlineRecipeInput,
        CreateProductWithRecipeRequest,
        ProductVariantDto,
        CreateProductVariantRequest,
        UpdateProductVariantRequest,
        ModifierGroupDto,
        CreateModifierGroupRequest,
        UpdateModifierGroupRequest,
        ModifierDto,
        UpsertModifierRequest,
        RecipeDto, RecipeIngredientDto, UpsertRecipeRequest, CloneRecipeRequest,
        ActivateRecipeRequest, ToggleRecipeActiveRequest, RecipeSummaryDto,
        RecipeVersionNodeDto, RecipeHistoryEventDto, RecipeHistoryDto, RecipeIngredientInput,
        HppSimulateInput, HppSimulationDto, ExpandedLineDto, HppCostDriverDto,
        HppChannelPreviewDto, RecipeHppContextDto, RecipeHppIngredientContextDto,
        RecipeHppQuoteOptionDto, RecipeHppSubCandidateDto, RecipeHppVariantOptionDto,
        PurchaseOrderItemInput, CreatePurchaseRequest, PurchaseOrderDto,
        InventoryLotDto, LotWriteOffRequest, LotWriteOffDto,
        InventoryAlertItemDto, InventoryAlertsDto,
        LinkedOrderInput, CreateProductionBatchRequest, UpdateProductionBatchRequest,
        CompleteProductionBatchRequest, ProductionBatchDto, ProductionBatchSummaryDto,
        BatchLinkedOrderDto, BatchSubstitutionDto, BatchMovementDto, BatchSubCandidateDto,
        ProductionBatchDetailDto, ProductionRecipeIngContextDto, ProductionLinkablePoDto,
        ProductionRecipeContextDto, BatchStockItemDto, BatchStockCheckDto,
        ShortageContributingOrderDto, MaterialShortageItemDto, MaterialShortageDto,
        OpenShiftRequest, CloseShiftRequest, CashierShiftDto,
        UpsertPoQuotaRequest, PoQuotaDto,
        OrderItemInput, CreateOrderRequest, OrderItemModifierDto, OrderItemDto,
        OrderPaymentDto, OrderDto, AddOrderPaymentRequest, VerifyPaymentRequest,
        TransitionOrderStatusRequest, VoidOrRefundOrderRequest, UpdateOrderDeliveryRequest,
        PublicOutletDto, PublicPaymentMethodDto, PublicDeliveryZoneDto, PublicStorefrontDto,
        PublicModifierDto, PublicModifierGroupDto, PublicVariantDto, PublicProductDto,
        CreatePublicOrderRequest, PublicOrderCreatedDto, PublicOrderItemDto, PublicOrderPaymentDto,
        PublicOrderStatusDto,
        GuestPaymentProofUploadUrlRequest,
        GuestProofUploadUrlDto,
        GuestPaymentProofRequest,
        CashLedgerEntryDto, CreateCashLedgerRequest, ReverseCashLedgerRequest, CashLedgerSummaryDto, CashLedgerDailyPointDto, CashLedgerKindBreakdownDto, CashLedgerCategoryBreakdownDto, ProfitAndLossDto,
        CreateOpnameLineInput,
        CreateOpnameRequest,
        StockOpnameLineDto,
        StockOpnameDto,
        WasteReasonBreakdownDto,
        WasteAnalyticsDto,
        CreateTransferItemInput,
        CreateTransferRequest,
        ReceiveTransferItemInput,
        ReceiveTransferRequest,
        StockTransferItemDto,
        StockTransferDto,
        SupplierPayableDto,
        SupplierPaymentDto,
        RecordSupplierPaymentRequest,
        CapexAssetDto,
        CreateCapexRequest,
        UpdateCapexRequest,
        CockpitPeriodDto,
        RevenueSeriesPointDto,
        CashOutSegmentDto,
        ChannelMixItemDto,
        PaymentMethodMixItemDto,
        PoPipelineStageDto,
        LotHealthSegmentDto,
        NextPayableDueDto,
        ProductionSummaryDto,
        LastCompletedOrderHintDto,
        CockpitAlertsSummaryDto,
        OutletCockpitSummaryDto,
        TopSkuProfitDto,
        OwnerCockpitDto,
        DrilldownOrderRowDto,
        DrilldownCashRowDto,
        DrilldownPaymentRowDto,
        CockpitDrilldownDto,
        PulseShiftDto,
        PulseStatusCountDto,
        PulsePickupItemDto,
        PulseProductionItemDto,
        PulseAlertItemDto,
        OperationalPulseDto,
        PromotionDto,
        PublicPromotionDto,
        CreatePromotionRequest,
        UpdatePromotionRequest,
        DeviceTokenDto,
        RegisterDeviceTokenRequest,
        NotificationLogDto,
        SendOrderNotificationRequest,
        OrderNotificationResultDto,
        PosSyncEventInput,
        PosSyncBatchRequest,
        PosSyncEventResultDto,
        PosSyncBatchData,
        PosSyncLotDto,
        PosSyncPullData,
        ShiftSummaryDto,
        PublicQueueItemDto,
        PublicQueueBoardDto,
        CheckAvailabilityRequest,
        VariantAvailabilityDto,
        TenantCustomerRefDto,
        DirectoryOutletDto,
        SaveCustomerTenantRequest,
        CustomerSavedTenantDto,
        CustomerOrderSummaryDto,
        FeatureModuleDto,
        PlanEntitlementDto,
        UpsertPlanEntitlementItem,
        UpdatePlanEntitlementsRequest,
        ResolvedTenantEntitlementDto,
        TenantDependencyFlagsDto,
        TenantEntitlementsOverviewDto,
        UpsertTenantOverrideRequest,
        DepartmentDto,
        UpsertDepartmentRequest,
        JobPositionDto,
        UpsertJobPositionRequest,
        WorkShiftTemplateDto,
        UpsertWorkShiftTemplateRequest,
        PublicHolidayDto,
        CreatePublicHolidayRequest,
        EmployeeDto,
        CreateEmployeeRequest,
        UpdateEmployeeRequest,
        EmployeeQrTokenDto,
        KioskDeviceDto,
        KioskDeviceCreatedDto,
        CreateKioskDeviceRequest,
        EmployeeScheduleDto,
        UpsertEmployeeScheduleRequest,
        AttendanceLogDto,
        ManualAttendanceRequest,
        KioskScheduleEntryDto,
        KioskClockRequest,
        KioskClockResultDto,
        LeaveTypeDto,
        CreateLeaveTypeRequest,
        LeaveRequestDto,
        CreateLeaveRequest,
        RequestDecisionInput,
        OvertimeRequestDto,
        CreateOvertimeRequest,
        CashAdvanceDto,
        CreateCashAdvanceRequest,
        PayrollComponentDto,
        CreatePayrollComponentRequest,
        UpdatePayrollComponentRequest,
        TaxTerBracketDto,
        CreateTaxTerBracketRequest,
        PayrollRunDto,
        PayrollItemDto,
        PayrollRunDetailDto,
        CreatePayrollRunRequest,
        CreateAdjustmentRunRequest,
        ChartOfAccountDto,
        CreateAccountRequest,
        AccountMappingRuleDto,
        UpsertMappingRuleRequest,
        FiscalPeriodDto,
        CutoverSummaryDto,
        ActivateCutoverRequest,
        JournalLineInputDto,
        CreateJournalRequest,
        JournalLineDto,
        JournalEntryDto,
        TrialBalanceRowDto,
        InventoryGlReconciliationDto,
        CustomerReceivableDto,
        CreateReceivableRequest,
        PayReceivableRequest,
        AssetDepreciationRunDto,
        RunDepreciationRequest,
        RecurringExpenseDto,
        CreateRecurringExpenseRequest,
        SettlementItemInputDto,
        CreateGatewaySettlementRequest,
        GatewaySettlementDto,
        SalesReportPointDto,
        SalesChannelBreakdownDto,
        SalesTopSkuDto,
        SalesReportDto,
        InventoryExpiringLotDto,
        InventoryReportDto,
        HrReportRowDto,
        HrReportDto,
        ReportScheduleDto,
        CreateReportScheduleRequest,
        UpdateReportScheduleRequest,
        UpdateAccountRequest,
        UpdateRecurringExpenseRequest,
        UpdateReceivableRequest,
        AccountLedgerLineDto,
        GatewaySettlementItemDto,
        GatewaySettlementDetailDto,
        UpdateDepartmentRequest,
        UpdateJobPositionRequest,
        UpdateWorkShiftTemplateRequest,
        UpdatePublicHolidayRequest,
        UpdateLeaveTypeRequest,
        UpdateTaxTerBracketRequest,
        ItemSubstitutionMembershipDto,
        ItemSubstitutionMembershipInput,
        SubstitutionGroupDto,
        SubstitutionGroupMemberPreviewDto,
        CreateSubstitutionGroupRequest,
        UpdateSubstitutionGroupRequest,
        SupplierItemPriceDto,
        CreateSupplierItemPriceRequest,
        UpdateSupplierItemPriceRequest,
        PoPriceStatsDto,
        SubstitutionAlternativeDto,
        ItemPriceIntelligenceDto,
        ProductPlanLineDto,
        ProductPlanScenarioDto,
        ProductPlanSummaryDto,
        ProductPlanDetailDto,
        PlanLineInputDto,
        CreateProductPlanRequest,
        UpdateProductPlanRequest,
        UpsertScenarioRequest,
        CloneScenarioRequest,
        SimulatePlanRequest, PromotePlanRequest, PromotePlanResponseDto,
        BepCapexAssetOptionDto, BepRecurringItemDto, BepScenarioConfigDto, BepDefaultsDto, BepPreviewRequest,
        PurchaseSummaryDto, InventoryLotSummaryDto, StockOpnameSummaryDto, UpdateOpnameRequest, PostOpnameRequest,
        GatewayReconSettlementDto,
        GatewayReconItemDetailDto,
        GatewayReconSettlementDetailDto,
        UnsettledGatewayPaymentDto,
        ReconDailyPointDto,
        ReconProviderBreakdownDto,
        ReconClearingAgingDto,
        GatewayReconSummaryDto,
        CreateSettlementItemV2,
        CreateSettlementV2Request,
        ReverseSettlementRequest,
        ImportSettlementCsvRequest,
        CsvPreviewRowDto,
        CsvSettlementPreviewDto,
        StockTransferSummaryDto, UpdateTransferRequest, SupplierPayablesSummaryDto
    ))
)]
pub struct ApiDoc;

pub async fn openapi_json() -> Json<utoipa::openapi::OpenApi> {
    Json(ApiDoc::openapi())
}
