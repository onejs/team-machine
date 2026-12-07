#import <LocalAuthentication/LocalAuthentication.h>
#import <Foundation/Foundation.h>

int tm_can_auth_touchid(void) {
    @autoreleasepool {
        LAContext *context = [[LAContext alloc] init];
        NSError *error = nil;
        return [context canEvaluatePolicy:LAPolicyDeviceOwnerAuthenticationWithBiometrics error:&error] ? 1 : 0;
    }
}

int tm_auth_touchid(const char* reason) {
    @autoreleasepool {
        LAContext *context = [[LAContext alloc] init];
        NSError *error = nil;
        if (![context canEvaluatePolicy:LAPolicyDeviceOwnerAuthenticationWithBiometrics error:&error]) {
            return 2; // not available
        }
        
        NSString *nsReason = [NSString stringWithUTF8String:reason ? reason : "Team Machine authentication"];
        dispatch_semaphore_t sema = dispatch_semaphore_create(0);
        __block int result = 1; // failure default
        
        [context evaluatePolicy:LAPolicyDeviceOwnerAuthenticationWithBiometrics
                 localizedReason:nsReason
                           reply:^(BOOL success, NSError * _Nullable evalError) {
            result = success ? 0 : 1;
            dispatch_semaphore_signal(sema);
        }];
        
        dispatch_semaphore_wait(sema, DISPATCH_TIME_FOREVER);
        return result;
    }
}
